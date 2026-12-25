use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::host::{AppHandle, Listener, Manager, Runtime};
use axum::http::StatusCode;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};

pub(super) mod development;

use crate::kivio_link::auth::AuthenticatedEnvironmentSession;
use crate::kivio_link::shell::{
    build_trimmed_shell_snapshot, ShellAggregateChange, ShellAggregateKind, ShellConversationRow,
    ShellResolvedChangeRow, ShellSnapshot,
};

/// Wire representation shared by HTTP, WebSocket and the receipt journal.
pub(super) enum RpcBody {
    Json(String),
    Raw(Vec<u8>),
}

pub(super) struct ApiError(pub StatusCode, pub Value);

impl ApiError {
    pub fn internal() -> Self {
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Remote Web operation failed".into(),
        )
    }

    pub fn forbidden() -> Self {
        Self(
            StatusCode::FORBIDDEN,
            "This operation is unavailable in Remote Web".into(),
        )
    }
}

pub(super) type ApiResult<T> = Result<T, ApiError>;
pub(super) type EventHandler = Box<dyn Fn(Value) + Send + Sync>;
pub(super) type Unlisten = Box<dyn FnOnce() + Send>;

pub(super) trait RemoteBackend: Send + Sync + 'static {
    fn rpc(
        &self,
        cmd: String,
        args: Value,
        session: &AuthenticatedEnvironmentSession,
        reserved_creation_id: Option<String>,
    ) -> impl Future<Output = ApiResult<RpcBody>> + Send;

    fn listen(&self, event: &str, handler: EventHandler) -> Unlisten;

    fn build_shell_snapshot(
        &self,
        snapshot_sequence: u64,
        omit_idle_subagents: bool,
        omit_older_settled: bool,
    ) -> impl Future<Output = ApiResult<ShellSnapshot>> + Send {
        async move {
            Ok(build_trimmed_shell_snapshot(
                snapshot_sequence,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                omit_idle_subagents,
                omit_older_settled,
            ))
        }
    }

    fn shell_lineage_rows(
        &self,
        _woken_id: &str,
    ) -> impl Future<Output = ApiResult<Vec<ShellConversationRow>>> + Send {
        async { Err(ApiError::internal()) }
    }

    fn resolve_shell_change_rows(
        &self,
        _changes: &[ShellAggregateChange],
    ) -> impl Future<Output = ApiResult<Option<Vec<ShellResolvedChangeRow>>>> + Send {
        async { Err(ApiError::internal()) }
    }
}

pub(super) struct HostBackend(pub AppHandle);

fn req_arg<T: DeserializeOwned>(args: &Value, camel: &str, snake: &str) -> ApiResult<T> {
    let val = args
        .get(camel)
        .or_else(|| (camel != snake).then(|| args.get(snake)).flatten())
        .cloned()
        .ok_or_else(|| {
            ApiError(
                StatusCode::BAD_REQUEST,
                format!("missing required argument `{camel}`").into(),
            )
        })?;
    serde_json::from_value(val).map_err(|err| {
        ApiError(
            StatusCode::BAD_REQUEST,
            format!("invalid argument `{camel}`: {err}").into(),
        )
    })
}

fn opt_arg<T: DeserializeOwned>(args: &Value, camel: &str, snake: &str) -> ApiResult<Option<T>> {
    let Some(val) = args
        .get(camel)
        .or_else(|| (camel != snake).then(|| args.get(snake)).flatten())
    else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    serde_json::from_value(val.clone())
        .map(Some)
        .map_err(|err| {
            ApiError(
                StatusCode::BAD_REQUEST,
                format!("invalid argument `{camel}`: {err}").into(),
            )
        })
}

fn vec_arg<T: DeserializeOwned>(args: &Value, camel: &str, snake: &str) -> ApiResult<Vec<T>> {
    Ok(opt_arg::<Vec<T>>(args, camel, snake)?.unwrap_or_default())
}

fn ok_body<T: Serialize>(val: T) -> ApiResult<RpcBody> {
    serde_json::to_string(&val)
        .map(RpcBody::Json)
        .map_err(|err| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("encode RPC response: {err}").into(),
            )
        })
}

fn ok_result<T: Serialize, E: Serialize>(res: Result<T, E>) -> ApiResult<RpcBody> {
    match res {
        Ok(val) => ok_body(val),
        Err(err) => {
            let err_val = serde_json::to_value(err)
                .unwrap_or_else(|_| Value::String("Command failed".into()));
            Err(ApiError(StatusCode::BAD_REQUEST, err_val))
        }
    }
}

async fn run_blocking<F, R>(f: F) -> ApiResult<R>
where
    F: FnOnce() -> ApiResult<R> + Send + 'static,
    R: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| ApiError::internal())?
}

fn has_native_channel_arg(value: &Value) -> bool {
    match value {
        Value::String(text) => text.starts_with("__CHANNEL__:"),
        Value::Array(values) => values.iter().any(has_native_channel_arg),
        Value::Object(values) => values.values().any(has_native_channel_arg),
        _ => false,
    }
}

async fn shell_conversations(
    app: &AppHandle,
    ids: Option<HashSet<String>>,
) -> ApiResult<Vec<ShellConversationRow>> {
    let repo = crate::chat::repository::repository(app);
    let items = match ids {
        Some(ids) if ids.is_empty() => return Ok(Vec::new()),
        Some(ids) => repo.list_by_ids(app, ids).await,
        None => repo.list(app, 0, usize::MAX, None, None, None).await,
    }
    .map_err(|_| ApiError::internal())?;
    let app = app.clone();
    run_blocking(move || {
        let pins = crate::chat::storage::load_conversation_pins(&app)
            .map_err(|_| ApiError::internal())?
            .into_values()
            .flatten()
            .map(|pin| pin.id)
            .collect();
        Ok(items
            .iter()
            .filter(|item| !item.archived)
            .map(|item| super::build_shell_row_for_item(&app, item, &pins))
            .collect())
    })
    .await
}

fn shell_value(row: impl Serialize) -> ApiResult<Value> {
    serde_json::to_value(row).map_err(|_| ApiError::internal())
}

type ChangedRows = HashMap<(ShellAggregateKind, String), Value>;

pub(super) fn resolve_changes(
    changes: &[ShellAggregateChange],
    mut rows: ChangedRows,
) -> ApiResult<Option<Vec<ShellResolvedChangeRow>>> {
    let mut result = Vec::with_capacity(changes.len());
    for change in changes {
        let row = rows.remove(&(change.aggregate_kind, change.aggregate_id.clone()));
        // Some command invalidations identify a collection or an interaction,
        // not a row. These require an authoritative snapshot on both transports.
        if row.is_none() && !change.event_type.ends_with(".deleted") {
            if change.event_type.starts_with("chat_")
                || change.event_type.starts_with("bots_")
                || change.event_type.ends_with(".patched")
            {
                return Ok(None);
            }
            return Err(ApiError::internal());
        }
        result.push(ShellResolvedChangeRow {
            aggregate_kind: change.aggregate_kind,
            aggregate_id: change.aggregate_id.clone(),
            sequence: change.sequence,
            deleted: row.is_none(),
            row,
            acknowledges_command: change.acknowledged_sequence == change.sequence
                && change.acknowledged_sequence > 0,
        });
    }
    Ok(Some(result))
}

impl RemoteBackend for HostBackend {
    async fn rpc(
        &self,
        cmd: String,
        args: Value,
        session: &AuthenticatedEnvironmentSession,
        reserved_creation_id: Option<String>,
    ) -> ApiResult<RpcBody> {
        if has_native_channel_arg(&args) {
            return Err(ApiError::forbidden());
        }

        let app = self.0.clone();
        if matches!(
            cmd.as_str(),
            "device_notifications"
                | "device_notifications_read"
                | "bots_transfer_host"
                | "chat_stop_run"
                | "chat_consent_run"
                | "mobile_catalog"
                | "bot_groups"
                | "bot_group_post"
                | "automation_cancel_run"
        ) && !session.has_full_environment_access()
        {
            return Err(ApiError::forbidden());
        }
        if cmd == "bots_transfer_return" && !session.has_write_access() {
            return Err(ApiError::forbidden());
        }
        if cmd == "bots_transfer_host" {
            let caller = (!session.is_local_admin()).then_some(session.session_id);
            return ok_result(
                crate::bots::remote::workbench::execute(
                    &app,
                    req_arg(&args, "input", "input")?,
                    caller,
                )
                .await,
            );
        }
        if matches!(
            cmd.as_str(),
            "device_push_key" | "device_push_subscribe" | "device_push_unsubscribe"
        ) {
            if !session.has_full_environment_access() || session.is_local_admin() {
                return Err(ApiError::forbidden());
            }
            if args["nativeUnifiedPush"].as_bool() == Some(true)
                && (session.subject != crate::kivio_link::auth::SUBJECT_CLOUD_CONNECT
                    || session.proof_key_thumbprint.is_none())
            {
                return Err(ApiError::forbidden());
            }
            let caller = session.session_id.to_string();
            let owner = session.proof_key_thumbprint.clone();
            return run_blocking(move || {
                ok_result(super::push::rpc(&app, &caller, owner, &cmd, args))
            })
            .await;
        }
        if cmd == "dock_capabilities" {
            return development::capabilities(app, session, args).await;
        }
        if let Some(command) = development::Command::parse(&cmd) {
            return command.dispatch(app, session, &cmd, args).await;
        }
        if !session.is_local_admin() {
            let app_check = app.clone();
            let cmd_check = cmd.clone();
            let args_check = args.clone();
            let developer = development::owner(session).is_some();
            run_blocking(move || validate_args(&app_check, &cmd_check, &args_check, developer))
                .await?;
        }

        // Check registered extension handlers first (e.g. peer-handoff RPC extensions).
        if let Some(gateway) = app.try_state::<Arc<super::RemoteWebGateway>>() {
            if let Some(handler_fut) = gateway.try_dispatch_extension_rpc(&app, &cmd, &args) {
                return match handler_fut.await {
                    Ok(val) => ok_body(val),
                    Err(err) => Err(ApiError(StatusCode::BAD_REQUEST, Value::String(err))),
                };
            }
        }

        dispatch_direct_rust_command(app, &cmd, args, reserved_creation_id).await
    }

    fn listen(&self, event: &str, handler: EventHandler) -> Unlisten {
        listen_event(&self.0, event, handler)
    }

    async fn build_shell_snapshot(
        &self,
        snapshot_sequence: u64,
        omit_idle_subagents: bool,
        omit_older_settled: bool,
    ) -> ApiResult<ShellSnapshot> {
        let app = self.0.clone();
        let all_threads = shell_conversations(&app, None).await?;
        let (projects, sets, bots) = run_blocking(move || {
            let projects = crate::chat::storage::get_projects(&app)
                .map_err(|_| ApiError::internal())?
                .into_iter()
                .map(shell_value)
                .collect::<ApiResult<_>>()?;
            let sets = crate::chat::storage::get_sets(&app)
                .map_err(|_| ApiError::internal())?
                .into_iter()
                .map(shell_value)
                .collect::<ApiResult<_>>()?;
            let bots = crate::bots::commands::bots_get_snapshot(app)
                .map_err(|_| ApiError::internal())?
                .bots
                .into_iter()
                .map(shell_value)
                .collect::<ApiResult<_>>()?;
            Ok((projects, sets, bots))
        })
        .await?;

        Ok(build_trimmed_shell_snapshot(
            snapshot_sequence,
            projects,
            sets,
            bots,
            all_threads,
            omit_idle_subagents,
            omit_older_settled,
        ))
    }

    async fn shell_lineage_rows(&self, woken_id: &str) -> ApiResult<Vec<ShellConversationRow>> {
        let mut ids = HashSet::new();
        if let Some(queue) = self
            .0
            .try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
        {
            let mut cursor = woken_id.to_owned();
            while ids.insert(cursor.clone()) {
                let Some(parent) = queue.delegation_owner(&cursor) else {
                    break;
                };
                cursor = parent;
            }
        }
        if ids.len() <= 1 {
            return Ok(Vec::new());
        }
        shell_conversations(&self.0, Some(ids)).await
    }

    async fn resolve_shell_change_rows(
        &self,
        changes: &[ShellAggregateChange],
    ) -> ApiResult<Option<Vec<ShellResolvedChangeRow>>> {
        use ShellAggregateKind::{Bot, Conversation, Project, Set};
        let mut wanted: HashMap<_, HashSet<_>> = HashMap::new();
        for ch in changes {
            wanted
                .entry(ch.aggregate_kind)
                .or_default()
                .insert(ch.aggregate_id.clone());
        }
        let mut rows = ChangedRows::new();
        if let Some(ids) = wanted.remove(&Conversation) {
            for row in shell_conversations(&self.0, Some(ids)).await? {
                rows.insert((Conversation, row.id.clone()), shell_value(row)?);
            }
        }
        if !wanted.is_empty() {
            let app = self.0.clone();
            rows = run_blocking(move || {
                if let Some(ids) = wanted.get(&Project) {
                    // Incremental reads must not run get_projects' legacy folder migration.
                    let index = crate::chat::storage::load_project_index(&app)
                        .map_err(|_| ApiError::internal())?;
                    for p in index.projects.into_iter().filter(|p| ids.contains(&p.id)) {
                        rows.insert((Project, p.id.clone()), shell_value(p)?);
                    }
                }
                if let Some(ids) = wanted.get(&Set) {
                    let sets =
                        crate::chat::storage::get_sets(&app).map_err(|_| ApiError::internal())?;
                    for s in sets.into_iter().filter(|s| ids.contains(&s.id)) {
                        rows.insert((Set, s.id.clone()), shell_value(s)?);
                    }
                }
                if let Some(ids) = wanted.get(&Bot) {
                    let snapshot = crate::bots::commands::bots_get_snapshot(app)
                        .map_err(|_| ApiError::internal())?;
                    for b in snapshot
                        .bots
                        .into_iter()
                        .filter(|b| ids.contains(&b.bot.id))
                    {
                        rows.insert((Bot, b.bot.id.clone()), shell_value(b)?);
                    }
                }
                Ok(rows)
            })
            .await?;
        }
        resolve_changes(changes, rows)
    }
}

/// Desktop and daemon dispatch to the same Rust command implementations.
#[allow(clippy::too_many_lines)]
async fn dispatch_direct_rust_command(
    app: AppHandle,
    cmd: &str,
    args: Value,
    reserved_creation_id: Option<String>,
) -> ApiResult<RpcBody> {
    match cmd {
        // ── Settings & Core System ──────────────────────────────────────────
        "mobile_catalog" => {
            let state = app.state::<crate::state::AppState>();
            let settings = state.settings_read();
            let mut models = Vec::new();
            for provider in &settings.providers {
                if provider.enabled && provider.authentication_ready() {
                    for id in &provider.enabled_models {
                        models.push(json!({"id": id, "name": id, "providerId": provider.id}));
                    }
                }
            }
            ok_body(json!({"models": models, "timeZone": iana_time_zone::get_timezone().ok()}))
        }
        "chat_stop_run" | "chat_consent_run" => {
            let state = app.state::<crate::state::AppState>();
            let conversation = req_arg::<String>(&args, "conversationId", "conversation_id")?;
            let run = req_arg::<String>(&args, "expectedRunId", "expected_run_id")?;
            if cmd == "chat_stop_run" {
                let outcome =
                    crate::chat::commands::interaction::stop_matching_run(&app, &conversation, run)
                        .await
                        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, e.into()))?
                        .ok_or_else(|| {
                            ApiError(StatusCode::CONFLICT, "Run already finished".into())
                        })?;
                if let Some(warning) = outcome.warning {
                    return ok_body(json!({"success": true, "warning": warning}));
                }
            } else {
                let granted = req_arg::<bool>(&args, "granted", "granted")?;
                state
                    .chat_interactions()
                    .respond_matching_consent(&conversation, &run, granted)
                    .map_err(|e| ApiError(StatusCode::CONFLICT, e.into()))?;
                crate::chat::protocol::resolve_session_consent(&app, &run);
            }
            ok_body(json!({"success": true}))
        }
        "get_settings" => {
            run_blocking(move || {
                let state = app.state::<crate::state::AppState>();
                ok_body(crate::commands::get_settings(app.clone(), state))
            })
            .await
        }
        "save_settings" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::commands::save_settings(
                    app.clone(),
                    state,
                    req_arg(&args, "settings", "settings")?,
                    req_arg(&args, "expectedVersion", "expected_version")?,
                )
                .await,
            )
        }
        "get_default_prompt_templates" => ok_body(crate::commands::get_default_prompt_templates()),
        "set_favorite_models" => {
            run_blocking(move || {
                let models = req_arg(&args, "models", "models")?;
                let state = app.state::<crate::state::AppState>();
                ok_result(crate::commands::set_favorite_models(
                    app.clone(),
                    state,
                    models,
                ))
            })
            .await
        }
        "mark_release_highlights_seen" => {
            run_blocking(move || {
                let ids = req_arg(&args, "ids", "ids")?;
                let state = app.state::<crate::state::AppState>();
                ok_result(crate::commands::mark_release_highlights_seen(
                    app.clone(),
                    state,
                    ids,
                ))
            })
            .await
        }
        "list_system_fonts" => {
            run_blocking(move || ok_body(crate::fonts::list_system_fonts())).await
        }
        "get_model_database" => {
            run_blocking(move || {
                let snapshot = crate::chat::model_database::snapshot();
                if args.get("knownSnapshotId").and_then(Value::as_str)
                    == Some(snapshot.snapshot_id.as_str())
                {
                    return ok_body(Value::Null);
                }
                ok_body(snapshot.as_ref())
            })
            .await
        }
        "update_model_database" => {
            ok_result(crate::chat::model_database::update_model_database(app).await)
        }
        "create_html_preview" => {
            let html = req_arg(&args, "html", "html")?;
            ok_result(crate::html_preview::create_html_preview(html))
        }
        "release_html_preview" => {
            let id = req_arg(&args, "id", "id")?;
            crate::html_preview::release_html_preview(id);
            ok_body(())
        }
        "fetch_models" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::commands::fetch_models(
                    state,
                    req_arg(&args, "providerId", "provider_id")?,
                    opt_arg(&args, "provider", "provider")?,
                    opt_arg(&args, "includeCapabilities", "include_capabilities")?,
                )
                .await,
            )
        }
        "test_provider_connection" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::commands::test_provider_connection(
                    state,
                    req_arg(&args, "providerId", "provider_id")?,
                    opt_arg(&args, "provider", "provider")?,
                )
                .await,
            )
        }
        "test_web_search" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::commands::test_web_search(
                    app.clone(),
                    state,
                    req_arg(&args, "config", "config")?,
                    req_arg(&args, "query", "query")?,
                    opt_arg(&args, "imagePath", "image_path")?,
                )
                .await,
            )
        }
        "network_proxy_test" => ok_result(
            crate::network_proxy::network_proxy_test(req_arg(&args, "settings", "settings")?).await,
        ),
        "check_github_latest_release" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(crate::updates::check_github_latest_release(state).await)
        }
        "extensions_list" => ok_result(crate::extensions::extensions_list(app).await),
        "usage_get_stats" => {
            ok_result(crate::usage::usage_get_stats(app, opt_arg(&args, "query", "query")?).await)
        }
        "usage_clear" => ok_result(crate::usage::usage_clear(app).await),
        "usage_sync_cli" => ok_result(
            crate::usage::usage_sync_cli(app, opt_arg(&args, "forcePrices", "force_prices")?).await,
        ),
        "get_request_debug_records" => {
            let state = app.state::<crate::state::AppState>();
            ok_body(crate::chat::commands::interaction::get_request_debug_records(state))
        }
        "clear_request_debug_records" => {
            let state = app.state::<crate::state::AppState>();
            crate::chat::commands::interaction::clear_request_debug_records(state);
            ok_body(())
        }
        "provider_oauth_account" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::provider_oauth::account::provider_oauth_account(
                    state,
                    req_arg(&args, "provider", "provider")?,
                )
                .await,
            )
        }
        "provider_oauth_usage" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::provider_oauth::usage::provider_oauth_usage(
                    state,
                    req_arg(&args, "provider", "provider")?,
                )
                .await,
            )
        }

        // ── Remote Web & Multi-Device / Kivio Link ──────────────────────────
        "remote_web_snapshot" => {
            let gateway = app.state::<Arc<super::RemoteWebGateway>>();
            ok_result(super::commands::remote_web_snapshot(gateway))
        }
        "remote_web_update_config" => {
            let gateway = app.state::<Arc<super::RemoteWebGateway>>();
            ok_result(
                super::commands::remote_web_update_config(
                    app.clone(),
                    gateway,
                    req_arg(&args, "config", "config")?,
                )
                .await,
            )
        }
        "remote_web_create_pairing" => {
            let gateway = app.state::<Arc<super::RemoteWebGateway>>();
            ok_result(super::commands::remote_web_create_pairing(
                gateway,
                opt_arg(&args, "preferredBaseUrl", "preferred_base_url")?,
                opt_arg(&args, "bindToSessionKey", "bind_to_session_key")?,
                opt_arg(&args, "boundThumbprint", "bound_thumbprint")?,
            ))
        }
        "remote_web_revoke_session" => {
            let gateway = app.state::<Arc<super::RemoteWebGateway>>();
            ok_result(super::commands::remote_web_revoke_session(
                app.clone(),
                gateway,
                req_arg(&args, "sessionId", "session_id")?,
            ))
        }
        "remote_web_reset_master_token" => {
            let gateway = app.state::<Arc<super::RemoteWebGateway>>();
            ok_result(super::commands::remote_web_reset_master_token(
                app.clone(),
                gateway,
            ))
        }
        "host_resources_snapshot" => {
            run_blocking(move || ok_body(crate::kivio_link::commands::host_resources_snapshot()))
                .await
        }
        "remote_sign_asset_url" => {
            run_blocking(move || {
                let path = req_arg(&args, "path", "path")?;
                let download = opt_arg(&args, "download", "download")?;
                let gateway = app.state::<Arc<super::RemoteWebGateway>>();
                ok_result(crate::kivio_link::commands::remote_sign_asset_url(
                    app.clone(),
                    gateway,
                    path,
                    download,
                ))
            })
            .await
        }
        "kivio_primary_local_info" => {
            ok_result(crate::kivio_link::commands::kivio_primary_local_info(app.clone()).await)
        }
        "kivio_link_host_snapshot" => {
            let gateway = app.state::<Arc<super::RemoteWebGateway>>();
            ok_result(crate::kivio_link::commands::kivio_link_host_snapshot(
                gateway,
            ))
        }
        "kivio_link_host_update" => {
            let gateway = app.state::<Arc<super::RemoteWebGateway>>();
            ok_result(
                crate::kivio_link::commands::kivio_link_host_update(
                    app.clone(),
                    gateway,
                    req_arg(&args, "config", "config")?,
                )
                .await,
            )
        }
        "kivio_link_approve_device" => {
            run_blocking(move || {
                let code = req_arg(&args, "thumbprintOrCode", "thumbprint_or_code")?;
                let gateway = app.state::<Arc<super::RemoteWebGateway>>();
                ok_result(crate::kivio_link::commands::kivio_link_approve_device(
                    app.clone(),
                    gateway,
                    code,
                ))
            })
            .await
        }
        "kivio_link_revoke_device" => {
            run_blocking(move || {
                let jkt = req_arg(&args, "thumbprint", "thumbprint")?;
                let gateway = app.state::<Arc<super::RemoteWebGateway>>();
                ok_result(crate::kivio_link::commands::kivio_link_revoke_device(
                    app.clone(),
                    gateway,
                    jkt,
                ))
            })
            .await
        }
        "kivio_client_store_read" => {
            run_blocking(move || {
                let key = req_arg(&args, "key", "key")?;
                ok_result(crate::kivio_link::commands::kivio_client_store_read(
                    app, key,
                ))
            })
            .await
        }
        "kivio_client_store_write" => {
            run_blocking(move || {
                let key = req_arg(&args, "key", "key")?;
                let value = opt_arg(&args, "value", "value")?;
                ok_result(crate::kivio_link::commands::kivio_client_store_write(
                    app, key, value,
                ))
            })
            .await
        }
        "kivio_ssh_environments_list" => {
            let client = app.state::<crate::kivio_link::ClientTunnels>();
            ok_result(crate::kivio_link::commands::kivio_ssh_environments_list(client).await)
        }
        "kivio_ssh_environment_connect" => {
            let client = app.state::<crate::kivio_link::ClientTunnels>();
            ok_result(
                crate::kivio_link::commands::kivio_ssh_environment_connect(
                    client,
                    req_arg(&args, "target", "target")?,
                )
                .await,
            )
        }
        "kivio_ssh_environment_disconnect" => {
            let client = app.state::<crate::kivio_link::ClientTunnels>();
            ok_result(
                crate::kivio_link::commands::kivio_ssh_environment_disconnect(
                    client,
                    req_arg(&args, "connectionId", "connection_id")?,
                )
                .await,
            )
        }
        "kivio_preview_tunnels_list" => {
            let client = app.state::<crate::kivio_link::ClientTunnels>();
            ok_result(crate::kivio_link::commands::kivio_preview_tunnels_list(
                client,
            ))
        }
        "kivio_preview_tunnel_open" => {
            let client = app.state::<crate::kivio_link::ClientTunnels>();
            ok_result(
                crate::kivio_link::commands::kivio_preview_tunnel_open(
                    client,
                    req_arg(&args, "environmentId", "environment_id")?,
                    opt_arg(&args, "remotePort", "remote_port")?,
                    opt_arg(&args, "localPort", "local_port")?,
                    opt_arg(&args, "mode", "mode")?,
                    opt_arg(&args, "previewWsUrl", "preview_ws_url")?,
                    opt_arg(&args, "bearerToken", "bearer_token")?,
                    opt_arg(&args, "dpopToken", "dpop_token")?,
                )
                .await,
            )
        }
        "kivio_preview_tunnel_close" => {
            let client = app.state::<crate::kivio_link::ClientTunnels>();
            ok_result(
                crate::kivio_link::commands::kivio_preview_tunnel_close(
                    client,
                    req_arg(&args, "tunnelId", "tunnel_id")?,
                )
                .await,
            )
        }

        // ── Chat Protocol, Catalog, & Conversations ─────────────────────────
        "chat_sync_state" => ok_result(
            crate::chat::protocol::chat_sync_state(app, req_arg(&args, "request", "request")?)
                .await,
        ),
        "chat_get_conversations" => ok_result(
            crate::chat::commands::catalog::chat_get_conversations(
                app,
                req_arg(&args, "offset", "offset")?,
                req_arg(&args, "limit", "limit")?,
                opt_arg(&args, "folder", "folder")?,
                opt_arg(&args, "projectId", "project_id")?,
                opt_arg(&args, "setId", "set_id")?,
                opt_arg(&args, "sidebar", "sidebar")?,
                opt_arg(&args, "botId", "bot_id")?,
            )
            .await,
        ),
        "chat_get_conversation_summaries" => ok_result(
            crate::chat::commands::catalog::chat_get_conversation_summaries(
                app,
                req_arg(&args, "ids", "ids")?,
            )
            .await,
        ),
        "chat_search_conversations" => {
            // Direct headless repository search using canonical "chat" scope label (zero WebviewWindow!).
            let query: String = req_arg(&args, "query", "query")?;
            let limit: usize = req_arg(&args, "limit", "limit")?;
            let scope: Option<crate::chat::storage::ConversationSearchScope> =
                opt_arg(&args, "scope", "scope")?;
            let res = crate::chat::repository::repository(&app)
                .search(&app, "chat", &query, limit, scope.unwrap_or_default())
                .await
                .map_err(crate::chat::repository::repository_error)
                .map(|conversations| {
                    json!({
                        "success": true,
                        "conversations": conversations,
                    })
                });
            ok_result(res)
        }
        "chat_query_conversations" => ok_result(
            crate::chat::commands::catalog::chat_query_conversations(
                app,
                opt_arg(&args, "offset", "offset")?,
                opt_arg(&args, "limit", "limit")?,
                opt_arg(&args, "sort", "sort")?,
                opt_arg(&args, "order", "order")?,
                opt_arg(&args, "q", "q")?,
                opt_arg(&args, "fullText", "full_text")?,
                opt_arg(&args, "shelf", "shelf")?,
                opt_arg(&args, "projectId", "project_id")?,
                opt_arg(&args, "setId", "set_id")?,
                opt_arg(&args, "assistantId", "assistant_id")?,
                opt_arg(&args, "providerId", "provider_id")?,
                opt_arg(&args, "runtimeKind", "runtime_kind")?,
            )
            .await,
        ),
        "chat_get_conversation" => ok_result(
            crate::chat::commands::catalog::chat_get_conversation(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
            )
            .await,
        ),
        "chat_get_conversation_window" => ok_result(
            crate::chat::commands::catalog::chat_get_conversation_window(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
                opt_arg(&args, "anchorMessageId", "anchor_message_id")?,
                opt_arg(&args, "deferToolResults", "defer_tool_results")?,
                opt_arg(&args, "markViewed", "mark_viewed")?,
            )
            .await,
        ),
        "chat_get_conversation_directory" => ok_result(
            crate::chat::commands::catalog::chat_get_conversation_directory(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
            )
            .await,
        ),
        "chat_get_conversation_page" => ok_result(
            crate::chat::commands::catalog::chat_get_conversation_page(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
                req_arg(&args, "before", "before")?,
                opt_arg(&args, "after", "after")?,
                opt_arg(&args, "deferToolResults", "defer_tool_results")?,
            )
            .await,
        ),
        "chat_get_tool_result" => ok_result(
            crate::chat::commands::history_tool_results::chat_get_tool_result(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
                req_arg(&args, "messageId", "message_id")?,
                req_arg(&args, "toolCallId", "tool_call_id")?,
                req_arg(&args, "expectedHash", "expected_hash")?,
            )
            .await,
        ),
        "chat_get_turn_diff" => ok_result(
            crate::chat::turn_diff::chat_get_turn_diff(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
                req_arg(&args, "diffId", "diff_id")?,
            )
            .await,
        ),
        "chat_create_conversation" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::catalog::create_with_reserved_id(
                    &app,
                    state.inner(),
                    opt_arg(&args, "providerId", "provider_id")?,
                    opt_arg(&args, "model", "model")?,
                    opt_arg(&args, "folder", "folder")?,
                    opt_arg(&args, "projectId", "project_id")?,
                    opt_arg(&args, "setId", "set_id")?,
                    opt_arg(&args, "assistantId", "assistant_id")?,
                    true,
                    None,
                    reserved_creation_id,
                )
                .await
                .map(|conversation| json!({"success": true, "conversation": conversation})),
            )
        }
        "chat_get_delegated_task" => {
            run_blocking(move || {
                ok_result(crate::chat::orchestration::chat_get_delegated_task(
                    app,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    req_arg(&args, "taskId", "task_id")?,
                    req_arg(&args, "threadId", "thread_id")?,
                ))
            })
            .await
        }
        "chat_get_delegation_projection" => {
            run_blocking(move || {
                ok_result(crate::chat::orchestration::chat_get_delegation_projection(
                    app,
                    req_arg(&args, "conversationId", "conversation_id")?,
                ))
            })
            .await
        }
        "chat_get_pending_delegation_parents" => {
            if let Some(queue) =
                app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
            {
                ok_body(crate::chat::orchestration::chat_get_pending_delegation_parents(queue))
            } else {
                ok_body(std::collections::BTreeSet::<String>::new())
            }
        }
        "chat_cancel_delegated_task" => ok_result(
            crate::chat::orchestration::chat_cancel_delegated_task(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
                req_arg(&args, "taskId", "task_id")?,
            )
            .await,
        ),
        "chat_list_background_tasks" => {
            let state = app.state::<crate::state::AppState>();
            ok_body(
                crate::chat::commands::interaction::chat_list_background_tasks(
                    state,
                    opt_arg(&args, "conversationId", "conversation_id")?,
                ),
            )
        }
        "chat_clear_finished_background_tasks" => {
            let state = app.state::<crate::state::AppState>();
            crate::chat::commands::interaction::chat_clear_finished_background_tasks(
                state,
                opt_arg(&args, "conversationId", "conversation_id")?,
            );
            ok_body(())
        }
        "chat_stop_external_background_task" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::interaction::chat_stop_external_background_task(
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    req_arg(&args, "taskId", "task_id")?,
                )
                .await,
            )
        }
        "chat_kill_background_command" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::interaction::chat_kill_background_command(
                    state,
                    req_arg(&args, "jobId", "job_id")?,
                ),
            )
        }
        "chat_get_assistants" => {
            ok_result(crate::chat::commands::catalog::chat_get_assistants(app).await)
        }
        "chat_create_assistant" => {
            run_blocking(move || {
                ok_result(crate::chat::commands::catalog::chat_create_assistant(
                    app,
                    req_arg(&args, "assistant", "assistant")?,
                ))
            })
            .await
        }
        "chat_update_assistant" => {
            run_blocking(move || {
                ok_result(crate::chat::commands::catalog::chat_update_assistant(
                    app,
                    req_arg(&args, "assistant", "assistant")?,
                ))
            })
            .await
        }
        "chat_duplicate_assistant" => {
            run_blocking(move || {
                ok_result(crate::chat::commands::catalog::chat_duplicate_assistant(
                    app,
                    req_arg(&args, "assistantId", "assistant_id")?,
                ))
            })
            .await
        }
        "chat_delete_assistant" => {
            run_blocking(move || {
                ok_result(crate::chat::commands::catalog::chat_delete_assistant(
                    app,
                    req_arg(&args, "assistantId", "assistant_id")?,
                ))
            })
            .await
        }
        "device_pending_interactions" => {
            ok_body(crate::chat::commands::catalog::device_pending_interactions(
                app.state::<crate::state::AppState>(),
            ))
        }
        "device_project_identities" => {
            ok_result(crate::chat::commands::catalog::device_project_identities(app).await)
        }
        "chat_get_projects" => {
            ok_result(crate::chat::commands::catalog::chat_get_projects(app).await)
        }
        "chat_reorder_projects" => {
            run_blocking(move || {
                ok_result(crate::chat::commands::catalog::chat_reorder_projects(
                    app,
                    req_arg(&args, "ids", "ids")?,
                ))
            })
            .await
        }
        "chat_create_project" => {
            run_blocking(move || {
                ok_result(crate::chat::commands::catalog::chat_create_project(
                    app,
                    req_arg(&args, "name", "name")?,
                    opt_arg(&args, "description", "description")?,
                    opt_arg(&args, "color", "color")?,
                    opt_arg(&args, "rootPath", "root_path")?,
                    opt_arg(&args, "ensureRootDir", "ensure_root_dir")?,
                ))
            })
            .await
        }
        "chat_update_project" => ok_result(
            crate::chat::commands::catalog::chat_update_project(
                app,
                req_arg(&args, "projectId", "project_id")?,
                opt_arg(&args, "name", "name")?,
                opt_arg(&args, "description", "description")?,
                opt_arg(&args, "descriptionSet", "description_set")?,
                opt_arg(&args, "color", "color")?,
                opt_arg(&args, "colorSet", "color_set")?,
                opt_arg(&args, "rootPath", "root_path")?,
                opt_arg(&args, "rootPathSet", "root_path_set")?,
            )
            .await,
        ),
        "chat_delete_project" => ok_result(
            crate::chat::commands::catalog::chat_delete_project(
                app,
                req_arg(&args, "projectId", "project_id")?,
            )
            .await,
        ),
        "chat_get_sets" => ok_result(crate::chat::commands::catalog::chat_get_sets(app).await),
        "chat_reorder_sets" => {
            run_blocking(move || {
                ok_result(crate::chat::commands::catalog::chat_reorder_sets(
                    app,
                    req_arg(&args, "ids", "ids")?,
                ))
            })
            .await
        }
        "chat_create_set" => {
            run_blocking(move || {
                ok_result(crate::chat::commands::catalog::chat_create_set(
                    app,
                    req_arg(&args, "name", "name")?,
                    opt_arg(&args, "systemPrompt", "system_prompt")?,
                    opt_arg(&args, "defaultAssistantId", "default_assistant_id")?,
                    opt_arg(&args, "color", "color")?,
                ))
            })
            .await
        }
        "chat_update_set" => {
            run_blocking(move || {
                ok_result(crate::chat::commands::catalog::chat_update_set(
                    app,
                    req_arg(&args, "setId", "set_id")?,
                    opt_arg(&args, "name", "name")?,
                    opt_arg(&args, "systemPrompt", "system_prompt")?,
                    opt_arg(&args, "systemPromptSet", "system_prompt_set")?,
                    opt_arg(&args, "defaultAssistantId", "default_assistant_id")?,
                    opt_arg(&args, "defaultAssistantIdSet", "default_assistant_id_set")?,
                    opt_arg(&args, "color", "color")?,
                    opt_arg(&args, "colorSet", "color_set")?,
                ))
            })
            .await
        }
        "chat_delete_set" => ok_result(
            crate::chat::commands::catalog::chat_delete_set(
                app,
                req_arg(&args, "setId", "set_id")?,
            )
            .await,
        ),
        "chat_get_conversation_pins" => {
            ok_result(crate::chat::commands::catalog::chat_get_conversation_pins(app).await)
        }
        "chat_set_conversation_pins" => {
            run_blocking(move || {
                ok_result(crate::chat::commands::catalog::chat_set_conversation_pins(
                    app,
                    req_arg(&args, "groupId", "group_id")?,
                    req_arg(&args, "pins", "pins")?,
                ))
            })
            .await
        }
        "chat_delete_conversation" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::mutations::chat_delete_conversation(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                )
                .await,
            )
        }
        "chat_update_conversation" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::mutations::chat_update_conversation(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    opt_arg(&args, "title", "title")?,
                    opt_arg(&args, "pinned", "pinned")?,
                    opt_arg(&args, "archived", "archived")?,
                    opt_arg(&args, "folder", "folder")?,
                    opt_arg(&args, "projectId", "project_id")?,
                    opt_arg(&args, "setId", "set_id")?,
                    opt_arg(&args, "providerId", "provider_id")?,
                    opt_arg(&args, "model", "model")?,
                    opt_arg(&args, "activeSkillId", "active_skill_id")?,
                    opt_arg(&args, "assistantId", "assistant_id")?,
                    opt_arg(&args, "knowledgeBaseIds", "knowledge_base_ids")?,
                    opt_arg(&args, "attachKnowledgeBaseIds", "attach_knowledge_base_ids")?,
                    opt_arg(&args, "forceKnowledgeSearch", "force_knowledge_search")?,
                    opt_arg(&args, "additionalDirectories", "additional_directories")?,
                    opt_arg(&args, "thinkingLevel", "thinking_level")?,
                    opt_arg(&args, "webSearchMode", "web_search_mode")?,
                    opt_arg(&args, "replyModels", "reply_models")?,
                )
                .await,
            )
        }
        "chat_regenerate_title" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::title::chat_regenerate_title(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                )
                .await,
            )
        }
        "chat_optimize_prompt" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::prompt_optimize::chat_optimize_prompt(
                    app.clone(),
                    state,
                    req_arg(&args, "text", "text")?,
                    opt_arg(&args, "conversationId", "conversation_id")?,
                )
                .await,
            )
        }
        "chat_bulk_update_conversations" => ok_result(
            crate::chat::commands::mutations::chat_bulk_update_conversations(
                app,
                req_arg(&args, "ids", "ids")?,
                opt_arg(&args, "pinned", "pinned")?,
                opt_arg(&args, "archived", "archived")?,
                opt_arg(&args, "projectId", "project_id")?,
                opt_arg(&args, "setId", "set_id")?,
            )
            .await,
        ),
        "chat_bulk_delete_conversations" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::mutations::chat_bulk_delete_conversations(
                    app.clone(),
                    state,
                    req_arg(&args, "ids", "ids")?,
                )
                .await,
            )
        }
        "chat_thinking_capabilities_for_model" => {
            let state = app.state::<crate::state::AppState>();
            ok_body(
                crate::chat::commands::reasoning::chat_thinking_capabilities_for_model(
                    state,
                    req_arg(&args, "model", "model")?,
                    opt_arg(&args, "providerId", "provider_id")?,
                ),
            )
        }
        "chat_update_message" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::mutations::chat_update_message(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    req_arg(&args, "messageId", "message_id")?,
                    req_arg(&args, "content", "content")?,
                )
                .await,
            )
        }
        "chat_delete_message" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::mutations::chat_delete_message(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    req_arg(&args, "messageId", "message_id")?,
                )
                .await,
            )
        }
        "chat_set_group_selection" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::mutations::chat_set_group_selection(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    req_arg(&args, "groupId", "group_id")?,
                    req_arg(&args, "messageId", "message_id")?,
                )
                .await,
            )
        }
        "chat_get_branches" => ok_result(
            crate::chat::commands::mutations::chat_get_branches(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
            )
            .await,
        ),
        "chat_switch_branch" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::mutations::chat_switch_branch(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    req_arg(&args, "branchId", "branch_id")?,
                )
                .await,
            )
        }
        "chat_reply_with_model" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::mutations::chat_reply_with_model(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    req_arg(&args, "messageId", "message_id")?,
                    req_arg(&args, "providerId", "provider_id")?,
                    req_arg(&args, "model", "model")?,
                    opt_arg(&args, "groupId", "group_id")?,
                )
                .await,
            )
        }
        "chat_regenerate_message" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::mutations::chat_regenerate_message(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    req_arg(&args, "messageId", "message_id")?,
                    opt_arg(&args, "newContent", "new_content")?,
                )
                .await,
            )
        }
        "chat_rewind_to_message" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::mutations::chat_rewind_to_message(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    req_arg(&args, "messageId", "message_id")?,
                )
                .await,
            )
        }
        "chat_fork_conversation" => ok_result(
            crate::chat::commands::mutations::chat_fork_conversation(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
                req_arg(&args, "messageId", "message_id")?,
                opt_arg(&args, "excludeAnchor", "exclude_anchor")?,
                opt_arg(&args, "createWorktree", "create_worktree")?,
                opt_arg(&args, "worktreeRepository", "worktree_repository")?,
            )
            .await,
        ),
        "chat_get_context_stats" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::context::chat_get_context_stats(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                )
                .await,
            )
        }
        "chat_compress_context" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::context::chat_compress_context(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                )
                .await,
            )
        }
        "chat_clear_context" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::context::chat_clear_context(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                )
                .await,
            )
        }
        "chat_set_agent_plan_mode" => ok_result(
            crate::chat::commands::interaction::chat_set_agent_plan_mode(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
                req_arg(&args, "mode", "mode")?,
            )
            .await,
        ),
        "chat_execute_agent_plan" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::interaction::chat_execute_agent_plan(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    opt_arg(&args, "messageId", "message_id")?,
                )
                .await,
            )
        }
        "chat_get_goal" => ok_result(
            crate::chat::goal::chat_get_goal(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
            )
            .await,
        ),
        "chat_start_goal" => ok_result(
            crate::chat::goal::chat_start_goal(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
                req_arg(&args, "objective", "objective")?,
            )
            .await,
        ),
        "chat_edit_goal" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::goal::chat_edit_goal(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    req_arg(&args, "objective", "objective")?,
                )
                .await,
            )
        }
        "chat_pause_goal" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::goal::chat_pause_goal(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                )
                .await,
            )
        }
        "chat_resume_goal" => ok_result(
            crate::chat::goal::chat_resume_goal(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
            )
            .await,
        ),
        "chat_cancel_goal" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::goal::chat_cancel_goal(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                )
                .await,
            )
        }
        "chat_set_goal_user_queue_pending" => {
            let state = app.state::<crate::state::AppState>();
            crate::chat::goal::chat_set_goal_user_queue_pending(
                state,
                req_arg(&args, "conversationId", "conversation_id")?,
                req_arg(&args, "pending", "pending")?,
            );
            ok_body(())
        }
        "chat_continue_goal" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::send::chat_continue_goal(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                )
                .await,
            )
        }
        "chat_send_message" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::send::chat_send_message(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    req_arg(&args, "content", "content")?,
                    vec_arg(&args, "attachments", "attachments")?,
                    opt_arg(&args, "textAttachments", "text_attachments")?,
                    opt_arg(&args, "activeSkillId", "active_skill_id")?,
                    opt_arg(&args, "planMessageId", "plan_message_id")?,
                    opt_arg(&args, "userMessageId", "user_message_id")?,
                    opt_arg(&args, "botDirectReplyTo", "bot_direct_reply_to")?,
                )
                .await,
            )
        }
        "chat_cancel_stream" => ok_result(
            crate::chat::commands::interaction::chat_cancel_stream(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
                opt_arg(&args, "scope", "scope")?,
            )
            .await,
        ),
        "chat_confirm_tool_call" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(crate::chat::commands::interaction::chat_confirm_tool_call(
                app.clone(),
                state,
                req_arg(&args, "interactionId", "interaction_id")?,
                req_arg(&args, "approved", "approved")?,
                opt_arg(&args, "always", "always")?,
                opt_arg(&args, "permissionMode", "permission_mode")?,
            ))
        }
        "chat_respond_session_consent" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::interaction::chat_respond_session_consent(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    req_arg(&args, "granted", "granted")?,
                ),
            )
        }
        "chat_submit_user_choice" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(crate::chat::commands::interaction::chat_submit_user_choice(
                app.clone(),
                state,
                req_arg(&args, "interactionId", "interaction_id")?,
                req_arg(&args, "answers", "answers")?,
                opt_arg(&args, "skipped", "skipped")?.unwrap_or(false),
            ))
        }
        "chat_steer_message" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::interaction::chat_steer_message(
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    req_arg(&args, "steerId", "steer_id")?,
                    req_arg(&args, "content", "content")?,
                    opt_arg(&args, "attachments", "attachments")?,
                    opt_arg(&args, "textAttachments", "text_attachments")?,
                )
                .await,
            )
        }
        "chat_follow_up_message" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::interaction::chat_follow_up_message(
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    req_arg(&args, "followUpId", "follow_up_id")?,
                    req_arg(&args, "content", "content")?,
                    vec_arg(&args, "attachments", "attachments")?,
                    opt_arg(&args, "textAttachments", "text_attachments")?,
                )
                .await,
            )
        }
        "chat_side_ask_stream" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::side_ask::chat_side_ask_stream(
                    app.clone(),
                    state,
                    req_arg(&args, "request", "request")?,
                )
                .await,
            )
        }
        "chat_side_ask_cancel" => {
            let state = app.state::<crate::state::AppState>();
            ok_body(crate::chat::commands::side_ask::chat_side_ask_cancel(
                state,
                req_arg(&args, "requestId", "request_id")?,
            ))
        }
        "chat_subagent_snapshot" => ok_result(
            crate::chat::sub_agent::commands::chat_subagent_snapshot(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
            )
            .await,
        ),
        "chat_subagent_waiting" => {
            let state = app.state::<crate::state::AppState>();
            ok_body(crate::chat::sub_agent::commands::chat_subagent_waiting(
                state,
                req_arg(&args, "conversationId", "conversation_id")?,
            ))
        }
        "chat_subagent_roles" => ok_result(
            crate::chat::sub_agent::commands::chat_subagent_roles(
                app,
                opt_arg(&args, "conversationId", "conversation_id")?,
            )
            .await,
        ),
        "chat_subagent_open" => ok_result(
            crate::chat::sub_agent::commands::chat_subagent_open(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
                req_arg(&args, "agentId", "agent_id")?,
                req_arg(&args, "expectedGeneration", "expected_generation")?,
            )
            .await,
        ),
        "chat_subagent_send" => ok_result(
            crate::chat::sub_agent::commands::chat_subagent_send(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
                req_arg(&args, "agentId", "agent_id")?,
                req_arg(&args, "expectedGeneration", "expected_generation")?,
                req_arg(&args, "content", "content")?,
            )
            .await,
        ),
        "chat_subagent_kill" => ok_result(
            crate::chat::sub_agent::commands::chat_subagent_kill(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
                req_arg(&args, "agentId", "agent_id")?,
                req_arg(&args, "expectedGeneration", "expected_generation")?,
            )
            .await,
        ),
        "chat_subagent_park" => ok_result(
            crate::chat::sub_agent::commands::chat_subagent_park(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
                req_arg(&args, "agentId", "agent_id")?,
                req_arg(&args, "expectedGeneration", "expected_generation")?,
            )
            .await,
        ),
        "chat_subagent_transcript" => ok_result(
            crate::chat::sub_agent::commands::chat_subagent_transcript(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
                req_arg(&args, "agentId", "agent_id")?,
                req_arg(&args, "expectedGeneration", "expected_generation")?,
                opt_arg(&args, "cursor", "cursor")?,
            )
            .await,
        ),
        "chat_subagent_activity" => ok_result(
            crate::chat::sub_agent::commands::chat_subagent_activity(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
            )
            .await,
        ),
        "chat_read_attachment" => ok_result(
            crate::chat::commands::attachments::chat_read_attachment(
                app,
                opt_arg(&args, "conversationId", "conversation_id")?,
                req_arg(&args, "path", "path")?,
                opt_arg(&args, "thumbnail", "thumbnail")?,
                opt_arg(&args, "workspaceRelative", "workspace_relative")?,
            )
            .await,
        ),
        "chat_artifacts_list" => ok_result(
            crate::chat::artifacts::chat_artifacts_list(
                app,
                opt_arg(&args, "importHistory", "import_history")?,
            )
            .await,
        ),
        "chat_save_pasted_image" => ok_result(
            crate::chat::commands::attachments::chat_save_pasted_image(
                req_arg(&args, "name", "name")?,
                req_arg(&args, "mimeType", "mime_type")?,
                req_arg(&args, "dataBase64", "data_base64")?,
            )
            .await,
        ),
        "chat_save_pasted_attachment" => ok_result(
            crate::chat::commands::attachments::chat_save_pasted_attachment(
                req_arg(&args, "name", "name")?,
                req_arg(&args, "dataBase64", "data_base64")?,
            )
            .await,
        ),
        "chat_inspect_attachment_paths" => {
            run_blocking(move || {
                let paths = req_arg(&args, "paths", "paths")?;
                ok_body(crate::chat::commands::attachments::chat_inspect_attachment_paths(paths))
            })
            .await
        }
        "chat_detect_external_agents" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::external_agents::commands::chat_detect_external_agents(
                    app.clone(),
                    state,
                    opt_arg(&args, "forceRefresh", "force_refresh")?,
                    opt_arg(&args, "conversationId", "conversation_id")?,
                )
                .await,
            )
        }
        "chat_detect_external_agent_models" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::external_agents::commands::chat_detect_external_agent_models(
                    app.clone(),
                    state,
                    req_arg(&args, "agentId", "agent_id")?,
                    opt_arg(&args, "conversationId", "conversation_id")?,
                    opt_arg(&args, "projectId", "project_id")?,
                    opt_arg(&args, "force", "force")?,
                    opt_arg(&args, "snapshotOnly", "snapshot_only")?,
                )
                .await,
            )
        }
        "chat_external_cli_account" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::external_agents::commands::chat_external_cli_account(
                    app.clone(),
                    state,
                    req_arg(&args, "agentId", "agent_id")?,
                    opt_arg(&args, "conversationId", "conversation_id")?,
                    opt_arg(&args, "projectId", "project_id")?,
                    opt_arg(&args, "mode", "mode")?,
                )
                .await,
            )
        }
        "chat_list_external_cli_slash_commands" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::external_agents::commands::chat_list_external_cli_slash_commands(
                    app.clone(),
                    state,
                    req_arg(&args, "agentId", "agent_id")?,
                    opt_arg(&args, "conversationId", "conversation_id")?,
                    opt_arg(&args, "projectId", "project_id")?,
                )
                .await,
            )
        }
        "chat_set_agent_runtime" => ok_result(
            crate::external_agents::commands::chat_set_agent_runtime(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
                req_arg(&args, "agentRuntime", "agent_runtime")?,
            )
            .await,
        ),
        "chat_list_composer_plugins" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::external_agents::composer_plugins::chat_list_composer_plugins(
                    app.clone(),
                    state,
                    opt_arg(&args, "agentId", "agent_id")?,
                    opt_arg(&args, "conversationId", "conversation_id")?,
                    opt_arg(&args, "projectId", "project_id")?,
                )
                .await,
            )
        }
        "chat_session_skills" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::chat::commands::catalog::chat_session_skills(
                    app.clone(),
                    state,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    opt_arg(&args, "reload", "reload")?,
                )
                .await,
            )
        }
        "chat_skills_list" => ok_body(
            crate::skills::chat_skills_list(
                app,
                opt_arg(&args, "skillScanPaths", "skill_scan_paths")?,
                opt_arg(&args, "projectCwd", "project_cwd")?,
            )
            .await,
        ),
        "chat_skills_read" => ok_body(
            crate::skills::chat_skills_read(
                app,
                req_arg(&args, "skillId", "skill_id")?,
                opt_arg(&args, "projectCwd", "project_cwd")?,
            )
            .await,
        ),
        "chat_mcp_list_tools" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::mcp::registry::chat_mcp_list_tools(
                    app.clone(),
                    state,
                    opt_arg(&args, "cachedOnly", "cached_only")?,
                )
                .await,
            )
        }
        "chat_mcp_server_status" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::mcp::registry::chat_mcp_server_status(
                    state,
                    req_arg(&args, "serverId", "server_id")?,
                )
                .await,
            )
        }
        "chat_mcp_list_tool_defs" => {
            let state = app.state::<crate::state::AppState>();
            let server_id: String = req_arg(&args, "serverId", "server_id")?;
            let allowed = {
                let settings = state.settings_read();
                settings.chat_tools.enabled
                    && settings.chat_tools.servers.iter().any(|server| {
                        server.id == server_id
                            && crate::mcp::registry::mcp_server_is_runtime_eligible(server)
                    })
            };
            if !allowed {
                return Err(ApiError::forbidden());
            }
            ok_result(
                crate::mcp::registry::chat_mcp_list_tool_defs(app.clone(), state, server_id).await,
            )
        }
        "chat_mcp_warmup" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::mcp::registry::chat_mcp_warmup(
                    app.clone(),
                    state,
                    opt_arg(&args, "serverIds", "server_ids")?,
                )
                .await,
            )
        }
        "chat_imported_history_stale" => {
            run_blocking(move || {
                let cid = req_arg(&args, "conversationId", "conversation_id")?;
                ok_body(crate::external_agents::commands::chat_imported_history_stale(app, cid))
            })
            .await
        }
        "chat_external_native_session_id" => {
            run_blocking(move || {
                let cid = req_arg(&args, "conversationId", "conversation_id")?;
                ok_body(crate::external_agents::commands::chat_external_native_session_id(app, cid))
            })
            .await
        }
        "chat_memory_get" => {
            run_blocking(move || ok_result(crate::chat::memory::chat_memory_get(app))).await
        }
        "chat_memory_save" => {
            run_blocking(move || {
                ok_result(crate::chat::memory::chat_memory_save(
                    app,
                    req_arg(&args, "layer", "layer")?,
                    req_arg(&args, "content", "content")?,
                    req_arg(&args, "expectedContent", "expected_content")?,
                ))
            })
            .await
        }
        "mcp_app_load_resource" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::mcp::registry::mcp_app_load_resource(
                    app.clone(),
                    state,
                    req_arg(&args, "origin", "origin")?,
                )
                .await,
            )
        }
        "mcp_app_call_tool" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::mcp::registry::mcp_app_call_tool(
                    app.clone(),
                    state,
                    req_arg(&args, "request", "request")?,
                )
                .await,
            )
        }

        // ── Bots & Bot DMs ──────────────────────────────────────────────────
        "bots_get_usage" => ok_result(
            crate::bots::commands::bots_get_usage(
                app,
                req_arg(&args, "botId", "bot_id")?,
                opt_arg(&args, "days", "days")?,
            )
            .await,
        ),
        "bots_list_pages" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bots_list_pages(
                    app,
                    req_arg(&args, "botId", "bot_id")?,
                ))
            })
            .await
        }
        "bots_open_page_preview" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bots_open_page_preview(
                    app,
                    req_arg(&args, "botId", "bot_id")?,
                    req_arg(&args, "pageId", "page_id")?,
                ))
            })
            .await
        }
        "bots_delete_page" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bots_delete_page(
                    app,
                    req_arg(&args, "botId", "bot_id")?,
                    req_arg(&args, "pageId", "page_id")?,
                ))
            })
            .await
        }
        "bots_get_snapshot" => {
            run_blocking(move || ok_result(crate::bots::commands::bots_get_snapshot(app))).await
        }
        "device_notifications" => {
            run_blocking(move || ok_result(crate::chat::inbox::device_notifications(app))).await
        }
        "device_notifications_read" => {
            run_blocking(move || {
                ok_result(crate::chat::inbox::device_notifications_read(
                    app,
                    req_arg(&args, "ids", "ids")?,
                ))
            })
            .await
        }
        "bots_transfer_return" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bots_transfer_return(
                    app,
                    req_arg(&args, "action", "action")?,
                    req_arg(&args, "botId", "bot_id")?,
                    req_arg(&args, "homeConversationId", "home_conversation_id")?,
                    req_arg(&args, "requestId", "request_id")?,
                    req_arg(&args, "fingerprint", "fingerprint")?,
                ))
            })
            .await
        }
        "bots_get_peer_request" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bots_get_peer_request(
                    app,
                    req_arg(&args, "requestId", "request_id")?,
                ))
            })
            .await
        }
        "bots_list_templates" => ok_body(crate::bots::commands::bots_list_templates()),
        "bots_create" => ok_result(
            crate::bots::commands::bots_create(app, req_arg(&args, "input", "input")?).await,
        ),
        "bots_open_home_chat" => ok_result(
            crate::bots::commands::bots_open_home_chat(app, req_arg(&args, "botId", "bot_id")?)
                .await,
        ),
        "bots_create_topic_chat" => ok_result(
            crate::bots::commands::bots_create_topic_chat(
                app,
                req_arg(&args, "botId", "bot_id")?,
                opt_arg(&args, "title", "title")?,
            )
            .await,
        ),
        "bots_update" => ok_result(
            crate::bots::commands::bots_update(
                app,
                req_arg(&args, "botId", "bot_id")?,
                req_arg(&args, "patch", "patch")?,
            )
            .await,
        ),
        "bots_reorder" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bots_reorder(
                    app,
                    req_arg(&args, "orderedIds", "ordered_ids")?,
                ))
            })
            .await
        }
        "bots_delete" => ok_result(
            crate::bots::commands::bots_delete(
                app,
                req_arg(&args, "botId", "bot_id")?,
                opt_arg(&args, "deleteHomeFolder", "delete_home_folder")?,
            )
            .await,
        ),
        "bots_read_home_doc" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bots_read_home_doc(
                    app,
                    req_arg(&args, "botId", "bot_id")?,
                    req_arg(&args, "fileName", "file_name")?,
                ))
            })
            .await
        }
        "bots_write_home_doc" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bots_write_home_doc(
                    app,
                    req_arg(&args, "botId", "bot_id")?,
                    req_arg(&args, "fileName", "file_name")?,
                    req_arg(&args, "content", "content")?,
                    opt_arg(&args, "expectedSignature", "expected_signature")?,
                ))
            })
            .await
        }
        "bots_list_items" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bots_list_items(
                    app,
                    req_arg(&args, "botId", "bot_id")?,
                    opt_arg(&args, "includeClosed", "include_closed")?,
                ))
            })
            .await
        }
        "bots_mark_items_seen" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bots_mark_items_seen(
                    app,
                    req_arg(&args, "botId", "bot_id")?,
                    opt_arg(&args, "seenEventId", "seen_event_id")?,
                ))
            })
            .await
        }
        "bots_get_item_detail" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bots_get_item_detail(
                    app,
                    req_arg(&args, "botId", "bot_id")?,
                    req_arg(&args, "number", "number")?,
                ))
            })
            .await
        }
        "bots_save_item" => ok_result(
            crate::bots::commands::bots_save_item(
                app,
                req_arg(&args, "botId", "bot_id")?,
                req_arg(&args, "input", "input")?,
            )
            .await,
        ),
        "bots_comment_item" => ok_result(
            crate::bots::commands::bots_comment_item(
                app,
                req_arg(&args, "botId", "bot_id")?,
                req_arg(&args, "number", "number")?,
                req_arg(&args, "body", "body")?,
                opt_arg(&args, "wakeBot", "wake_bot")?,
                opt_arg(&args, "requestId", "request_id")?,
            )
            .await,
        ),
        "bots_answer_needs_you" => ok_result(
            crate::bots::commands::bots_answer_needs_you(
                app,
                req_arg(&args, "botId", "bot_id")?,
                req_arg(&args, "number", "number")?,
                req_arg(&args, "expectedVersion", "expected_version")?,
                req_arg(&args, "answers", "answers")?,
                opt_arg(&args, "note", "note")?,
                req_arg(&args, "requestId", "request_id")?,
            )
            .await,
        ),
        "bots_list_memory_history" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bots_list_memory_history(
                    app,
                    req_arg(&args, "botId", "bot_id")?,
                    opt_arg(&args, "limit", "limit")?,
                ))
            })
            .await
        }
        "bots_undo_memory_change" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bots_undo_memory_change(
                    app,
                    req_arg(&args, "botId", "bot_id")?,
                    req_arg(&args, "historyId", "history_id")?,
                ))
            })
            .await
        }
        "bots_run_tidy_up_now" => ok_result(
            crate::bots::commands::bots_run_tidy_up_now(app, req_arg(&args, "botId", "bot_id")?)
                .await,
        ),
        "bot_groups" | "bot_group_post" => {
            let write = cmd == "bot_group_post";
            let _lock = crate::bots::direct::admission_lock(&app).await;
            {
                use crate::bots::store::direct::groups;
                if write {
                    ok_result(groups::post(&app, req_arg(&args, "input", "input")?))
                } else {
                    ok_result(groups::list(
                        &app,
                        req_arg(&args, "botId", "bot_id")?,
                        opt_arg(&args, "before", "before")?,
                    ))
                }
            }
        }
        "bot_dm_contacts" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bot_dm_contacts(
                    app,
                    req_arg(&args, "botId", "bot_id")?,
                ))
            })
            .await
        }
        "bot_dm_receiving_topics" => ok_result(
            crate::bots::commands::bot_dm_receiving_topics(app, req_arg(&args, "botId", "bot_id")?)
                .await,
        ),
        "bot_dm_page" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bot_dm_page(
                    app,
                    req_arg(&args, "botId", "bot_id")?,
                    req_arg(&args, "peerBotId", "peer_bot_id")?,
                    opt_arg(&args, "threadId", "thread_id")?,
                    opt_arg(&args, "messageId", "message_id")?,
                    opt_arg(&args, "before", "before")?,
                    opt_arg(&args, "after", "after")?,
                    opt_arg(&args, "limit", "limit")?,
                ))
            })
            .await
        }
        "bot_dm_retry" => ok_result(
            crate::bots::commands::bot_dm_retry(
                app,
                req_arg(&args, "botId", "bot_id")?,
                req_arg(&args, "messageId", "message_id")?,
            )
            .await,
        ),
        "bot_dm_rebind" => ok_result(
            crate::bots::commands::bot_dm_rebind(
                app,
                req_arg(&args, "botId", "bot_id")?,
                req_arg(&args, "messageId", "message_id")?,
                req_arg(&args, "conversationId", "conversation_id")?,
                req_arg(&args, "bindingVersion", "binding_version")?,
            )
            .await,
        ),

        // ── IM Channels ─────────────────────────────────────────────────────
        "im_snapshot" => {
            run_blocking(move || {
                let gateway = app.state::<crate::im::ImGateway>();
                ok_result(crate::im::commands::im_snapshot(app.clone(), gateway))
            })
            .await
        }
        "im_create_channel" => {
            run_blocking(move || {
                let input = req_arg(&args, "input", "input")?;
                let gateway = app.state::<crate::im::ImGateway>();
                ok_result(crate::im::commands::im_create_channel(
                    app.clone(),
                    gateway,
                    input,
                ))
            })
            .await
        }
        "im_update_channel" => {
            run_blocking(move || {
                let id = req_arg(&args, "id", "id")?;
                let patch = req_arg(&args, "patch", "patch")?;
                let gateway = app.state::<crate::im::ImGateway>();
                ok_result(crate::im::commands::im_update_channel(
                    app.clone(),
                    gateway,
                    id,
                    patch,
                ))
            })
            .await
        }
        "im_delete_channel" => {
            run_blocking(move || {
                let id = req_arg(&args, "id", "id")?;
                let gateway = app.state::<crate::im::ImGateway>();
                ok_result(crate::im::commands::im_delete_channel(
                    app.clone(),
                    gateway,
                    id,
                ))
            })
            .await
        }
        "im_reconnect_channel" => {
            run_blocking(move || {
                let id = req_arg(&args, "id", "id")?;
                let gateway = app.state::<crate::im::ImGateway>();
                ok_result(crate::im::commands::im_reconnect_channel(
                    app.clone(),
                    gateway,
                    id,
                ))
            })
            .await
        }
        "im_test_channel" => {
            let platform = req_arg(&args, "platform", "platform")?;
            // Local admin RPC may reach this arm too. Only the desktop IPC
            // action may bring up a macOS consent dialog.
            #[cfg(target_os = "macos")]
            if platform == crate::im::types::ImPlatform::Imessage {
                return ok_body(crate::im::adapters::imessage::test_without_prompt().await);
            }
            let gateway = app.state::<crate::im::ImGateway>();
            ok_result(
                crate::im::commands::im_test_channel(
                    app.clone(),
                    gateway,
                    opt_arg(&args, "channelId", "channel_id")?,
                    platform,
                    opt_arg(&args, "secrets", "secrets")?,
                    opt_arg(&args, "platformOptions", "platform_options")?,
                )
                .await,
            )
        }
        "im_approve_pairing" => {
            let gateway = app.state::<crate::im::ImGateway>();
            ok_result(
                crate::im::commands::im_approve_pairing(
                    app.clone(),
                    gateway,
                    req_arg(&args, "code", "code")?,
                )
                .await,
            )
        }
        "im_reject_pairing" => {
            run_blocking(move || {
                let code = req_arg(&args, "code", "code")?;
                let gateway = app.state::<crate::im::ImGateway>();
                ok_result(crate::im::commands::im_reject_pairing(
                    app.clone(),
                    gateway,
                    code,
                ))
            })
            .await
        }
        "im_remove_allowed_sender" => {
            run_blocking(move || {
                let channel_id = req_arg(&args, "channelId", "channel_id")?;
                let sender_id = req_arg(&args, "senderId", "sender_id")?;
                let gateway = app.state::<crate::im::ImGateway>();
                ok_result(crate::im::commands::im_remove_allowed_sender(
                    app.clone(),
                    gateway,
                    channel_id,
                    sender_id,
                ))
            })
            .await
        }

        // ── Scheduled Tasks ─────────────────────────────────────────────────
        "scheduled_tasks_snapshot" => {
            run_blocking(move || {
                ok_body(crate::scheduled_tasks::commands::scheduled_tasks_snapshot(
                    app,
                ))
            })
            .await
        }
        "scheduled_task_save" => ok_result(
            crate::scheduled_tasks::commands::scheduled_task_save(
                app,
                req_arg(&args, "task", "task")?,
            )
            .await,
        ),
        "scheduled_task_delete" => {
            run_blocking(move || {
                ok_result(crate::scheduled_tasks::commands::scheduled_task_delete(
                    app,
                    req_arg(&args, "id", "id")?,
                ))
            })
            .await
        }
        "scheduled_task_set_enabled" => {
            run_blocking(move || {
                ok_result(
                    crate::scheduled_tasks::commands::scheduled_task_set_enabled(
                        app,
                        req_arg(&args, "id", "id")?,
                        req_arg(&args, "enabled", "enabled")?,
                    ),
                )
            })
            .await
        }
        "scheduled_task_runs" => {
            run_blocking(move || {
                ok_result(crate::scheduled_tasks::commands::scheduled_task_runs(
                    app,
                    req_arg(&args, "id", "id")?,
                ))
            })
            .await
        }
        "scheduled_task_run_now" => {
            run_blocking(move || {
                ok_result(crate::scheduled_tasks::commands::scheduled_task_run_now(
                    app,
                    req_arg(&args, "id", "id")?,
                ))
            })
            .await
        }
        "scheduled_task_preview" => {
            let schedule = req_arg(&args, "schedule", "schedule")?;
            ok_result(crate::scheduled_tasks::commands::scheduled_task_preview(
                schedule,
            ))
        }
        "scheduled_task_run_delete" => {
            run_blocking(move || {
                ok_result(crate::scheduled_tasks::commands::scheduled_task_run_delete(
                    app,
                    req_arg(&args, "taskId", "task_id")?,
                    req_arg(&args, "runId", "run_id")?,
                ))
            })
            .await
        }
        "scheduled_task_cancel_run" => ok_result(
            crate::scheduled_tasks::commands::scheduled_task_cancel_run(
                app,
                req_arg(&args, "taskId", "task_id")?,
                req_arg(&args, "runId", "run_id")?,
            )
            .await,
        ),
        "scheduled_tasks_runs_dashboard" => {
            run_blocking(move || {
                ok_result(
                    crate::scheduled_tasks::commands::scheduled_tasks_runs_dashboard(
                        app,
                        opt_arg(&args, "limit", "limit")?,
                    ),
                )
            })
            .await
        }
        "scheduled_task_webhook_status" => {
            run_blocking(move || {
                ok_result(
                    crate::scheduled_tasks::commands::scheduled_task_webhook_status(
                        app,
                        req_arg(&args, "id", "id")?,
                    ),
                )
            })
            .await
        }

        // ── Automations ─────────────────────────────────────────────────────
        "automation_list" => ok_result(crate::automation::commands::automation_list(app).await),
        "automation_get" => ok_result(
            crate::automation::commands::automation_get(app, req_arg(&args, "id", "id")?).await,
        ),
        "automation_save" => {
            run_blocking(move || {
                ok_result(crate::automation::commands::automation_save(
                    app,
                    req_arg(&args, "automation", "automation")?,
                ))
            })
            .await
        }
        "automation_delete" => {
            run_blocking(move || {
                ok_result(crate::automation::commands::automation_delete(
                    app,
                    req_arg(&args, "id", "id")?,
                ))
            })
            .await
        }
        "automation_set_enabled" => {
            run_blocking(move || {
                ok_result(crate::automation::commands::automation_set_enabled(
                    app,
                    req_arg(&args, "id", "id")?,
                    req_arg(&args, "enabled", "enabled")?,
                ))
            })
            .await
        }
        "automation_run" => {
            run_blocking(move || {
                ok_result(crate::automation::commands::automation_run(
                    app,
                    req_arg(&args, "id", "id")?,
                    opt_arg(&args, "untilNodeId", "until_node_id")?,
                ))
            })
            .await
        }
        "automation_test_node" => {
            run_blocking(move || {
                ok_result(crate::automation::commands::automation_test_node(
                    app,
                    req_arg(&args, "id", "id")?,
                    req_arg(&args, "nodeId", "node_id")?,
                    req_arg(&args, "input", "input")?,
                ))
            })
            .await
        }
        "automation_validate" => {
            let automation = req_arg(&args, "automation", "automation")?;
            ok_body(crate::automation::commands::automation_validate(automation))
        }
        "automation_cancel_run" => {
            run_blocking(move || {
                ok_result(crate::automation::commands::automation_cancel_run(
                    app,
                    req_arg(&args, "id", "id")?,
                    req_arg(&args, "expectedRunId", "expected_run_id")?,
                ))
            })
            .await
        }
        "automation_cancel" => {
            run_blocking(move || {
                ok_result(crate::automation::commands::automation_cancel(
                    app,
                    req_arg(&args, "id", "id")?,
                ))
            })
            .await
        }
        "automation_active_run" => ok_result(
            crate::automation::commands::automation_active_run(app, req_arg(&args, "id", "id")?)
                .await,
        ),
        "automation_runs_list" => ok_result(
            crate::automation::commands::automation_runs_list(app, req_arg(&args, "id", "id")?)
                .await,
        ),
        "automation_run_get" => ok_result(
            crate::automation::commands::automation_run_get(
                app,
                req_arg(&args, "id", "id")?,
                req_arg(&args, "runId", "run_id")?,
            )
            .await,
        ),
        "chat_workflow_runs" => ok_result(
            crate::automation::commands::chat_workflow_runs(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
            )
            .await,
        ),

        // ── Workspace Board & Dock ──────────────────────────────────────────
        "workspace_board_snapshot" => {
            ok_result(crate::chat::workspace_board::workspace_board_snapshot(app).await)
        }
        "workspace_board_project_git" => ok_result(
            crate::chat::workspace_board::workspace_board_project_git(
                app,
                req_arg(&args, "projectId", "project_id")?,
            )
            .await,
        ),
        "workspace_board_update_config" => ok_result(
            crate::chat::workspace_board::workspace_board_update_config(
                app,
                req_arg(&args, "patch", "patch")?,
            )
            .await,
        ),
        "workspace_board_update_items" => ok_result(
            crate::chat::workspace_board::workspace_board_update_items(
                app,
                req_arg(&args, "updates", "updates")?,
            )
            .await,
        ),
        "dock_resolve_cwd" => ok_result(
            crate::dock::dock_resolve_cwd(
                app,
                opt_arg(&args, "conversationId", "conversation_id")?,
                opt_arg(&args, "projectId", "project_id")?,
            )
            .await,
        ),
        "dock_project_repositories" => ok_result(
            crate::dock::git::dock_project_repositories(req_arg(&args, "workdir", "workdir")?)
                .await,
        ),
        "dock_project_icon" => ok_result(
            crate::dock::fs::dock_project_icon(req_arg(&args, "workdir", "workdir")?).await,
        ),
        "dock_fs_list" => ok_result(
            crate::dock::fs::dock_fs_list(
                req_arg(&args, "workdir", "workdir")?,
                opt_arg(&args, "path", "path")?,
                opt_arg(&args, "maxResults", "max_results")?,
                opt_arg(&args, "showHidden", "show_hidden")?,
                opt_arg(&args, "expandedPaths", "expanded_paths")?,
            )
            .await,
        ),
        "dock_fs_search" => ok_result(
            crate::dock::fs::dock_fs_search(
                req_arg(&args, "workdir", "workdir")?,
                req_arg(&args, "query", "query")?,
                opt_arg(&args, "maxResults", "max_results")?,
                opt_arg(&args, "showHidden", "show_hidden")?,
            )
            .await,
        ),
        "dock_fs_page" => {
            run_blocking(move || {
                ok_result(crate::dock::fs::mobile_page(
                    &req_arg::<String>(&args, "workdir", "workdir")?,
                    req_arg(&args, "path", "path")?,
                    req_arg(&args, "offset", "offset")?,
                ))
            })
            .await
        }
        "dock_fs_read" => ok_result(
            crate::dock::fs::dock_fs_read(
                req_arg(&args, "workdir", "workdir")?,
                req_arg(&args, "path", "path")?,
            )
            .await,
        ),
        "dock_git_status" => ok_result(
            crate::dock::git::dock_git_status(req_arg(&args, "workdir", "workdir")?).await,
        ),
        "dock_git_snapshot" => ok_result(
            crate::dock::git::dock_git_snapshot(
                req_arg(&args, "workdir", "workdir")?,
                opt_arg(&args, "includeDiffStat", "include_diff_stat")?,
            )
            .await,
        ),
        "dock_git_diff" => ok_result(
            crate::dock::git::dock_git_diff(
                req_arg(&args, "workdir", "workdir")?,
                opt_arg(&args, "mode", "mode")?,
                opt_arg(&args, "path", "path")?,
            )
            .await,
        ),
        "dock_git_log" => ok_result(
            crate::dock::git::dock_git_log(
                req_arg(&args, "workdir", "workdir")?,
                opt_arg(&args, "limit", "limit")?,
                opt_arg(&args, "skip", "skip")?,
                opt_arg(&args, "allBranches", "all_branches")?,
            )
            .await,
        ),
        "dock_git_commit_diff" => ok_result(
            crate::dock::git::dock_git_commit_diff(
                req_arg(&args, "workdir", "workdir")?,
                req_arg(&args, "commit", "commit")?,
                opt_arg(&args, "path", "path")?,
            )
            .await,
        ),
        "dock_git_branches" => ok_result(
            crate::dock::git::dock_git_branches(req_arg(&args, "workdir", "workdir")?).await,
        ),
        "dock_git_diff_stat" => ok_result(
            crate::dock::git::dock_git_diff_stat(req_arg(&args, "workdir", "workdir")?).await,
        ),
        "dock_pr_list" => ok_result(
            crate::dock::pull_requests::dock_pr_list(
                req_arg(&args, "workdir", "workdir")?,
                req_arg(&args, "state", "state")?,
                opt_arg(&args, "after", "after")?,
            )
            .await,
        ),
        "dock_pr_links" => ok_result(
            crate::dock::pull_requests::dock_pr_links(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
                opt_arg(&args, "workdir", "workdir")?,
            )
            .await,
        ),
        "dock_pr_detail" => ok_result(
            crate::dock::pull_requests::dock_pr_detail(
                app,
                req_arg(&args, "workdir", "workdir")?,
                req_arg(&args, "number", "number")?,
                opt_arg(&args, "conversationId", "conversation_id")?,
            )
            .await,
        ),

        // ── Knowledge Base, Notes, Market, Plugins, Media Station ───────────
        "kb_list_libraries" => {
            ok_result(crate::chat::knowledge_base::commands::kb_list_libraries(app).await)
        }
        "kb_list_documents" => ok_result(
            crate::chat::knowledge_base::commands::kb_list_documents(
                app,
                req_arg(&args, "kbId", "kb_id")?,
            )
            .await,
        ),
        "notes_list" => ok_result(crate::notes::notes_list(app).await),
        "notes_search" => {
            ok_result(crate::notes::notes_search(app, req_arg(&args, "query", "query")?).await)
        }
        "notes_read" => ok_result(crate::notes::notes_read(app, req_arg(&args, "id", "id")?).await),
        "notes_create" => ok_result(
            crate::notes::notes_create(
                app,
                req_arg(&args, "title", "title")?,
                req_arg(&args, "content", "content")?,
                req_arg(&args, "folder", "folder")?,
                req_arg(&args, "origin", "origin")?,
            )
            .await,
        ),
        "notes_update" => ok_result(
            crate::notes::notes_update(
                app,
                req_arg(&args, "id", "id")?,
                req_arg(&args, "edit", "edit")?,
            )
            .await,
        ),
        "notes_delete" => {
            ok_result(crate::notes::notes_delete(app, req_arg(&args, "id", "id")?).await)
        }
        "notes_trash_list" => ok_result(crate::notes::notes_trash_list(app).await),
        "notes_restore" => {
            ok_result(crate::notes::notes_restore(app, req_arg(&args, "id", "id")?).await)
        }
        "notes_folders_list" => ok_result(crate::notes::notes_folders_list(app).await),
        "notes_folder_create" => {
            ok_result(crate::notes::notes_folder_create(app, req_arg(&args, "name", "name")?).await)
        }
        "notes_folder_rename" => ok_result(
            crate::notes::notes_folder_rename(
                app,
                req_arg(&args, "old", "old")?,
                req_arg(&args, "new", "new")?,
            )
            .await,
        ),
        "notes_folder_delete" => {
            ok_result(crate::notes::notes_folder_delete(app, req_arg(&args, "name", "name")?).await)
        }
        "market_snapshot" => ok_result(crate::market::market_snapshot(app).await),
        "market_refresh" => ok_result(crate::market::market_refresh(app).await),
        "market_install" => {
            ok_result(crate::market::market_install(app, req_arg(&args, "id", "id")?).await)
        }
        "market_uninstall" => {
            ok_result(crate::market::market_uninstall(app, req_arg(&args, "id", "id")?).await)
        }
        "market_set_enabled" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(
                crate::market::market_set_enabled(
                    app.clone(),
                    state,
                    req_arg(&args, "id", "id")?,
                    req_arg(&args, "enabled", "enabled")?,
                )
                .await,
            )
        }
        "plugins_list" => ok_result(crate::plugins::plugins_list(app).await),
        "plugins_list_cached" => {
            let state = app.state::<crate::state::AppState>();
            ok_result(crate::plugins::plugins_list_cached(state))
        }
        "plugin_packages_list" => ok_result(crate::plugins::packages::plugin_packages_list().await),
        "plugin_marketplaces_list" => {
            ok_result(crate::plugins::marketplaces::plugin_marketplaces_list().await)
        }
        "media_station_list" => {
            ok_result(crate::chat::media_station::media_station_list(app).await)
        }
        "media_station_read" => crate::chat::media_station::read_bytes(
            app,
            req_arg(&args, "id", "id")?,
            req_arg(&args, "index", "index")?,
        )
        .await
        .map(RpcBody::Raw)
        .map_err(|error| ApiError(StatusCode::BAD_REQUEST, error.into())),
        "media_station_reference" => ok_result(
            crate::chat::media_station::media_station_reference(
                app,
                req_arg(&args, "id", "id")?,
                req_arg(&args, "index", "index")?,
            )
            .await,
        ),
        "media_station_start" => ok_result(
            crate::chat::media_station::media_station_start(
                app,
                req_arg(&args, "request", "request")?,
            )
            .await,
        ),
        "media_station_cancel" => ok_result(
            crate::chat::media_station::media_station_cancel(app, req_arg(&args, "id", "id")?)
                .await,
        ),
        "media_station_resume" => ok_result(
            crate::chat::media_station::media_station_resume(app, req_arg(&args, "id", "id")?)
                .await,
        ),
        "media_station_delete" => ok_result(
            crate::chat::media_station::media_station_delete(app, req_arg(&args, "ids", "ids")?)
                .await,
        ),

        // ── Peer Links & Thread Handoff Extension Hooks ─────────────────────
        "kivio_peer_settings"
        | "kivio_peer_client_pairing"
        | "kivio_peer_thread_relay"
        | "kivio_peer_handoff" => Err(ApiError(
            StatusCode::NOT_IMPLEMENTED,
            format!("Peer extension command `{cmd}` is not registered on this host").into(),
        )),

        _ => Err(ApiError::forbidden()),
    }
}

pub(super) fn listen_event<R: Runtime>(
    app: &AppHandle<R>,
    event: &str,
    handler: EventHandler,
) -> Unlisten {
    let id = app.listen(event, move |event| {
        if let Ok(payload) = serde_json::from_str(event.payload()) {
            handler(payload);
        }
    });
    let app = app.clone();
    Box::new(move || app.unlisten(id))
}

/// Commands permitted only for authenticated local host-admin callers (`PrimaryLocal`
/// desktop reusing a local `kivio up` daemon, or `kivio pair` / `kivio status` / `kivio link` CLI).
pub(super) fn local_admin_rpc_allowed(cmd: &str) -> bool {
    rpc_allowed(cmd)
        || matches!(
            cmd,
            "remote_web_create_pairing"
                | "remote_web_update_config"
                | "remote_web_revoke_session"
                | "remote_web_reset_master_token"
                | "kivio_primary_local_info"
                | "kivio_link_host_snapshot"
                | "kivio_link_host_update"
                | "kivio_link_approve_device"
                | "kivio_link_revoke_device"
                | "kivio_client_store_read"
                | "kivio_client_store_write"
                | "kivio_ssh_environments_list"
                | "kivio_ssh_environment_connect"
                | "kivio_ssh_environment_disconnect"
                | "kivio_preview_tunnels_list"
                | "kivio_preview_tunnel_open"
                | "kivio_preview_tunnel_close"
        )
}

// Admit remote workbench commands individually so desktop-only OS commands do not become HTTP endpoints.
pub(super) fn rpc_allowed(cmd: &str) -> bool {
    matches!(
        cmd,
        "get_settings"
            | "save_settings"
            | "get_default_prompt_templates"
            | "set_favorite_models"
            | "mark_release_highlights_seen"
            | "list_system_fonts"
            | "get_model_database"
            | "update_model_database"
            | "remote_web_snapshot"
            | "remote_sign_asset_url"
            | "host_resources_snapshot"
            | "kivio_peer_settings"
            | "kivio_peer_client_pairing"
            | "kivio_peer_thread_relay"
            | "kivio_peer_handoff"
            | "create_html_preview"
            | "release_html_preview"
            | "fetch_models"
            | "test_provider_connection"
            | "test_web_search"
            | "network_proxy_test"
            | "check_github_latest_release"
            | "extensions_list"
            | "usage_get_stats"
            | "usage_clear"
            | "usage_sync_cli"
            | "get_request_debug_records"
            | "clear_request_debug_records"
            | "provider_oauth_account"
            | "provider_oauth_usage"
            | "chat_sync_state"
            | "chat_get_conversations"
            | "chat_get_conversation_summaries"
            | "chat_search_conversations"
            | "chat_query_conversations"
            | "chat_get_conversation"
            | "chat_get_conversation_window"
            | "chat_get_conversation_directory"
            | "chat_get_conversation_page"
            | "chat_get_tool_result"
            | "chat_get_turn_diff"
            | "chat_create_conversation"
            | "chat_get_delegated_task"
            | "chat_get_delegation_projection"
            | "chat_get_pending_delegation_parents"
            | "chat_cancel_delegated_task"
            | "chat_list_background_tasks"
            | "chat_clear_finished_background_tasks"
            | "chat_stop_external_background_task"
            | "chat_kill_background_command"
            | "chat_get_assistants"
            | "chat_create_assistant"
            | "chat_update_assistant"
            | "chat_duplicate_assistant"
            | "chat_delete_assistant"
            | "device_project_identities"
            | "device_pending_interactions"
            | "chat_get_projects"
            | "chat_reorder_projects"
            | "chat_create_project"
            | "chat_update_project"
            | "chat_delete_project"
            | "chat_get_sets"
            | "chat_reorder_sets"
            | "chat_create_set"
            | "chat_update_set"
            | "chat_delete_set"
            | "chat_get_conversation_pins"
            | "chat_set_conversation_pins"
            | "chat_delete_conversation"
            | "chat_update_conversation"
            | "chat_regenerate_title"
            | "chat_optimize_prompt"
            | "chat_bulk_update_conversations"
            | "chat_bulk_delete_conversations"
            | "chat_thinking_capabilities_for_model"
            | "chat_update_message"
            | "chat_delete_message"
            | "chat_set_group_selection"
            | "chat_get_branches"
            | "chat_switch_branch"
            | "chat_reply_with_model"
            | "chat_regenerate_message"
            | "chat_rewind_to_message"
            | "chat_fork_conversation"
            | "chat_get_context_stats"
            | "chat_compress_context"
            | "chat_clear_context"
            | "chat_set_agent_plan_mode"
            | "chat_execute_agent_plan"
            | "chat_get_goal"
            | "chat_start_goal"
            | "chat_edit_goal"
            | "chat_pause_goal"
            | "chat_resume_goal"
            | "chat_cancel_goal"
            | "chat_set_goal_user_queue_pending"
            | "chat_continue_goal"
            | "chat_send_message"
            | "chat_cancel_stream"
            | "chat_stop_run"
            | "chat_consent_run"
            | "mobile_catalog"
            | "chat_confirm_tool_call"
            | "chat_respond_session_consent"
            | "chat_submit_user_choice"
            | "chat_steer_message"
            | "chat_follow_up_message"
            | "chat_side_ask_stream"
            | "chat_side_ask_cancel"
            | "chat_subagent_snapshot"
            | "chat_subagent_waiting"
            | "chat_subagent_roles"
            | "chat_subagent_open"
            | "chat_subagent_send"
            | "chat_subagent_kill"
            | "chat_subagent_park"
            | "chat_subagent_transcript"
            | "chat_subagent_activity"
            | "chat_read_attachment"
            | "chat_artifacts_list"
            | "chat_save_pasted_image"
            | "chat_save_pasted_attachment"
            | "chat_inspect_attachment_paths"
            | "chat_detect_external_agents"
            | "chat_detect_external_agent_models"
            | "chat_external_cli_account"
            | "chat_list_external_cli_slash_commands"
            | "chat_set_agent_runtime"
            | "chat_list_composer_plugins"
            | "chat_session_skills"
            | "chat_skills_list"
            | "chat_skills_read"
            | "chat_mcp_list_tools"
            | "chat_mcp_server_status"
            | "chat_mcp_list_tool_defs"
            | "chat_mcp_warmup"
            | "chat_imported_history_stale"
            | "chat_external_native_session_id"
            | "chat_memory_get"
            | "chat_memory_save"
            | "mcp_app_load_resource"
            | "mcp_app_call_tool"
            | "bots_get_snapshot"
            | "bots_get_usage"
            | "bots_list_pages"
            | "bots_open_page_preview"
            | "bots_delete_page"
            | "bots_get_peer_request"
            | "bots_transfer_return"
            | "bots_transfer_host"
            | "device_notifications"
            | "device_notifications_read"
            | "device_push_key"
            | "device_push_subscribe"
            | "device_push_unsubscribe"
            | "bots_list_templates"
            | "bots_create"
            | "bots_open_home_chat"
            | "bots_create_topic_chat"
            | "bots_update"
            | "bots_reorder"
            | "bots_delete"
            | "bots_read_home_doc"
            | "bots_write_home_doc"
            | "bots_list_items"
            | "bots_mark_items_seen"
            | "bots_get_item_detail"
            | "bots_save_item"
            | "bots_comment_item"
            | "bots_answer_needs_you"
            | "bots_list_memory_history"
            | "bots_undo_memory_change"
            | "bots_run_tidy_up_now"
            | "bot_groups"
            | "bot_group_post"
            | "bot_dm_contacts"
            | "bot_dm_receiving_topics"
            | "bot_dm_page"
            | "bot_dm_retry"
            | "bot_dm_rebind"
            | "im_snapshot"
            | "im_create_channel"
            | "im_update_channel"
            | "im_delete_channel"
            | "im_reconnect_channel"
            | "im_test_channel"
            | "im_approve_pairing"
            | "im_reject_pairing"
            | "im_remove_allowed_sender"
            | "scheduled_tasks_snapshot"
            | "scheduled_task_save"
            | "scheduled_task_delete"
            | "scheduled_task_set_enabled"
            | "scheduled_task_runs"
            | "scheduled_task_run_now"
            | "scheduled_task_preview"
            | "scheduled_task_run_delete"
            | "scheduled_task_cancel_run"
            | "scheduled_tasks_runs_dashboard"
            | "scheduled_task_webhook_status"
            | "automation_list"
            | "automation_get"
            | "automation_save"
            | "automation_delete"
            | "automation_set_enabled"
            | "automation_run"
            | "automation_test_node"
            | "automation_validate"
            | "automation_cancel_run"
            | "automation_cancel"
            | "automation_active_run"
            | "automation_runs_list"
            | "automation_run_get"
            | "chat_workflow_runs"
            | "workspace_board_snapshot"
            | "workspace_board_project_git"
            | "workspace_board_update_config"
            | "workspace_board_update_items"
            | "dock_resolve_cwd"
            | "dock_capabilities"
            | "dock_project_repositories"
            | "dock_project_icon"
            | "dock_fs_list"
            | "dock_fs_search"
            | "dock_fs_page"
            | "dock_fs_read"
            | "dock_git_status"
            | "dock_git_snapshot"
            | "dock_git_diff"
            | "dock_git_log"
            | "dock_git_commit_diff"
            | "dock_git_branches"
            | "dock_git_diff_stat"
            | "dock_pr_list"
            | "dock_pr_links"
            | "dock_pr_detail"
            | "kb_list_libraries"
            | "kb_list_documents"
            | "notes_list"
            | "notes_search"
            | "notes_read"
            | "notes_create"
            | "notes_update"
            | "notes_delete"
            | "notes_trash_list"
            | "notes_restore"
            | "notes_folders_list"
            | "notes_folder_create"
            | "notes_folder_rename"
            | "notes_folder_delete"
            | "market_snapshot"
            | "market_refresh"
            | "market_install"
            | "market_uninstall"
            | "market_set_enabled"
            | "plugins_list"
            | "plugins_list_cached"
            | "plugin_packages_list"
            | "plugin_marketplaces_list"
            | "media_station_list"
            | "media_station_read"
            | "media_station_reference"
            | "media_station_start"
            | "media_station_cancel"
            | "media_station_resume"
            | "media_station_delete"
    )
}

pub(super) fn data_root(app: &AppHandle) -> ApiResult<PathBuf> {
    app.path()
        .app_data_dir()
        .map_err(|_| ApiError::internal())?
        .canonicalize()
        .map_err(|_| ApiError::internal())
}

pub(super) fn private_asset(relative: &Path) -> bool {
    relative.components().any(|part| {
        let name = part.as_os_str().to_string_lossy().to_ascii_lowercase();
        name.starts_with('.')
            || name.contains(':')
            || name.starts_with("settings-recovery-")
            || matches!(
                name.as_str(),
                "kivio_link"
                    | "remote_web"
                    | "provider-oauth"
                    | "vault"
                    | "external-cli-providers"
                    | "credentials"
                    | "auth.json"
                    | "settings.json"
                    | "webdav.json"
                    | "secrets.json"
                    | "mcp-oauth"
                    | "server-runtime.json"
            )
            || name.contains(".sqlite")
    })
}

/// Explicit allowlist of app-data subdirectories that may be served as static
/// assets or attachments to a Remote Web browser, paired with `private_asset`
/// as defense-in-depth.
pub(super) fn allowed_asset(relative: &Path) -> bool {
    if private_asset(relative) {
        return false;
    }
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(name) => parts.push(name.to_string_lossy().to_ascii_lowercase()),
            _ => return false,
        }
    }
    if parts.len() < 2 {
        return false;
    }
    match parts[0].as_str() {
        "assets" | "conversations" | "media-station" | "media_station" | "artifacts"
        | "lens-history" | "notes" => true,
        // Under bots/<slug>/..., expose only user-uploaded inbox and reference files.
        "bots" => parts.len() >= 4 && matches!(parts[2].as_str(), "inbox" | "references"),
        _ => false,
    }
}

fn canonical_file(path: &Path) -> ApiResult<PathBuf> {
    let path = path.canonicalize().map_err(|_| ApiError::forbidden())?;
    path.is_file()
        .then_some(path)
        .ok_or_else(ApiError::forbidden)
}

fn is_valid_pasted_file(path: &Path) -> bool {
    let Ok(paste_dir) = std::env::temp_dir().join("kivio-chat-paste").canonicalize() else {
        return false;
    };
    path.parent() == Some(paste_dir.as_path())
        && path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("paste-"))
}

fn validate_pasted_paths(paths: &[Value]) -> ApiResult<()> {
    if paths.is_empty() {
        return Ok(());
    }
    for path in paths {
        let path = path.as_str().ok_or_else(ApiError::forbidden)?;
        let path = canonical_file(Path::new(path))?;
        if !is_valid_pasted_file(&path) {
            return Err(ApiError::forbidden());
        }
    }
    Ok(())
}

fn validate_media_reference_paths_in(paths: &[Value], data_root: &Path) -> ApiResult<()> {
    if paths.is_empty() {
        return Ok(());
    }
    for path in paths {
        let path = path.as_str().ok_or_else(ApiError::forbidden)?;
        let canonical = canonical_file(Path::new(path))?;
        if is_valid_pasted_file(&canonical) {
            continue;
        }
        let allowed_data_media = canonical.strip_prefix(data_root).is_ok_and(|relative| {
            allowed_asset(relative)
                && relative.components().next().is_some_and(|first| {
                    matches!(
                        first
                            .as_os_str()
                            .to_string_lossy()
                            .to_ascii_lowercase()
                            .as_str(),
                        "media-station" | "media_station" | "conversations"
                    )
                })
        });
        if !allowed_data_media {
            return Err(ApiError::forbidden());
        }
    }
    Ok(())
}

fn mcp_servers_security_changed(
    current: &[crate::settings::ChatMcpServer],
    next: &[crate::settings::ChatMcpServer],
) -> bool {
    let current_by_id: HashMap<&str, &crate::settings::ChatMcpServer> = current
        .iter()
        .map(|server| (server.id.as_str(), server))
        .collect();
    for server in next {
        let Some(prev) = current_by_id.get(server.id.as_str()) else {
            return true;
        };
        if prev.transport != server.transport
            || prev.command != server.command
            || prev.args != server.args
            || prev.env != server.env
            || prev.cwd != server.cwd
            || prev.url != server.url
            || prev.headers != server.headers
            || prev.enabled_tools != server.enabled_tools
            || prev.connector_id != server.connector_id
            || serde_json::to_value(&prev.auth).ok() != serde_json::to_value(&server.auth).ok()
            || (!prev.enabled && server.enabled)
        {
            return true;
        }
    }
    false
}

fn settings_security_changed(
    current: &crate::settings::Settings,
    next: &crate::settings::Settings,
) -> bool {
    if current.chat_tools.approval_policy != next.chat_tools.approval_policy
        || (!current.chat_tools.enabled && next.chat_tools.enabled)
        || current.chat_tools.project_approval_policies != next.chat_tools.project_approval_policies
        || current.chat_tools.native_tools.working_directory.trim()
            != next.chat_tools.native_tools.working_directory.trim()
        || current.lens.web_search.tinyfish_mcp_url.trim()
            != next.lens.web_search.tinyfish_mcp_url.trim()
        || current.lens.web_search.exa_mcp_url.trim() != next.lens.web_search.exa_mcp_url.trim()
        || serde_json::to_value(&current.lens.web_search.tinyfish_mcp_auth).ok()
            != serde_json::to_value(&next.lens.web_search.tinyfish_mcp_auth).ok()
    {
        return true;
    }
    if serde_json::to_value(&current.chat_tools.hooks).ok()
        != serde_json::to_value(&next.chat_tools.hooks).ok()
    {
        return true;
    }
    if mcp_servers_security_changed(&current.chat_tools.servers, &next.chat_tools.servers) {
        return true;
    }
    if serde_json::to_value(&current.chat_tools.lsp_servers).ok()
        != serde_json::to_value(&next.chat_tools.lsp_servers).ok()
    {
        return true;
    }
    false
}

fn create_project_args_forbidden(args: &Value) -> bool {
    let has_root = |key: &str| match args.get(key) {
        None | Some(Value::Null) => false,
        Some(Value::String(text)) => !text.trim().is_empty(),
        Some(_) => true,
    };
    has_root("rootPath")
        || has_root("root_path")
        || args.get("ensureRootDir").and_then(Value::as_bool) == Some(true)
        || args.get("ensure_root_dir").and_then(Value::as_bool) == Some(true)
}

fn update_project_root_path_changed(args: &Value, current_root: Option<&str>) -> bool {
    let raw_root = args.get("rootPath").or_else(|| args.get("root_path"));
    let root_path_present = raw_root.is_some_and(|value| !value.is_null());
    let root_path_set = args
        .get("rootPathSet")
        .or_else(|| args.get("root_path_set"))
        .and_then(Value::as_bool)
        .unwrap_or(root_path_present);
    if !root_path_set {
        return false;
    }
    let next_root = match raw_root {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        }
        Some(_) => return true,
    };
    let current = current_root.map(str::trim).filter(|text| !text.is_empty());
    next_root != current
}

fn is_host_privileged_automation_node(node_type: &str) -> bool {
    matches!(
        node_type,
        "action.command" | "action.file" | "action.clipboard"
    )
}

fn load_existing_automation(app: &AppHandle, id: &str) -> Option<crate::automation::Automation> {
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return None;
    }
    let dir = app.path().app_data_dir().ok()?.join("automations");
    let path = dir.join(format!("{id}.json"));
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn automation_save_has_forbidden_nodes(
    next: &crate::automation::Automation,
    existing: Option<&crate::automation::Automation>,
) -> bool {
    fn incoming_sources<'a>(
        automation: &'a crate::automation::Automation,
        target_id: &str,
    ) -> Vec<(&'a str, Option<&'a str>, Option<&'a str>)> {
        let mut sources: Vec<(&'a str, Option<&'a str>, Option<&'a str>)> = automation
            .edges
            .iter()
            .filter(|edge| edge.target == target_id)
            .map(|edge| {
                (
                    edge.source.as_str(),
                    edge.source_handle.as_deref(),
                    edge.target_handle.as_deref(),
                )
            })
            .collect();
        sources.sort_unstable();
        sources
    }
    for node in &next.nodes {
        if !is_host_privileged_automation_node(&node.node_type) {
            continue;
        }
        let Some(existing) = existing else {
            return true;
        };
        let unchanged_node = existing.nodes.iter().any(|prev| {
            prev.id == node.id && prev.node_type == node.node_type && prev.data == node.data
        });
        if !unchanged_node
            || incoming_sources(next, &node.id) != incoming_sources(existing, &node.id)
        {
            return true;
        }
    }
    false
}

fn scheduled_task_precheck_forbidden(
    next: Option<&crate::scheduled_tasks::types::TaskPrecheck>,
    existing: Option<&crate::scheduled_tasks::types::TaskPrecheck>,
) -> bool {
    fn normalize<'a>(
        precheck: Option<&'a crate::scheduled_tasks::types::TaskPrecheck>,
    ) -> Option<(&'a str, u32)> {
        precheck
            .map(|item| (item.command.trim(), item.timeout_seconds))
            .filter(|(cmd, _)| !cmd.is_empty())
    }
    match normalize(next) {
        None => false,
        Some(next_pc) => Some(next_pc) != normalize(existing),
    }
}

fn validate_im_channel(app: &AppHandle, cmd: &str, args: &Value) -> ApiResult<()> {
    let input = match cmd {
        "im_create_channel" => &args["input"],
        "im_update_channel" => &args["patch"],
        "im_test_channel" => args,
        _ => return Ok(()),
    };
    let existing = if cmd == "im_update_channel" || cmd == "im_test_channel" {
        let id = if cmd == "im_update_channel" {
            args["id"].as_str()
        } else {
            args.get("channelId")
                .or_else(|| args.get("channel_id"))
                .and_then(Value::as_str)
        };
        id.map(|id| {
            app.state::<crate::im::ImGateway>()
                .store
                .get_channel(id)
                .map_err(|_| ApiError::forbidden())
        })
        .transpose()?
        .flatten()
    } else {
        None
    };
    validate_im_channel_input(cmd, input, existing.as_ref())
}

fn validate_im_channel_input(
    cmd: &str,
    input: &Value,
    existing: Option<&crate::im::types::ImChannelConfig>,
) -> ApiResult<()> {
    use crate::im::types::ImPlatform;

    let submitted_platform = input
        .get("platform")
        .and_then(Value::as_str)
        .and_then(ImPlatform::from_db);
    if submitted_platform == Some(ImPlatform::Imessage)
        || existing.is_some_and(|channel| channel.platform == ImPlatform::Imessage)
    {
        return Err(ApiError::forbidden());
    }
    let stored_platform = existing.as_ref().map(|channel| channel.platform);
    if cmd == "im_test_channel"
        && stored_platform.is_some()
        && stored_platform != submitted_platform
    {
        return Err(ApiError::forbidden());
    }
    let platform = if cmd == "im_update_channel" {
        stored_platform
    } else {
        submitted_platform
    };
    let options = [input, &input["platformOptions"], &input["platform_options"]];
    if options.iter().any(|options| {
        ["imessageDbPath", "imessage_db_path"].iter().any(|key| {
            options.get(*key).is_some_and(|value| {
                !value.is_null() && value.as_str().is_none_or(|path| !path.trim().is_empty())
            })
        })
    }) {
        return Err(ApiError::forbidden());
    }
    if let Some(platform @ (ImPlatform::Onebot | ImPlatform::Mattermost | ImPlatform::Matrix)) =
        platform
    {
        let previous = existing
            .filter(|channel| channel.platform == platform)
            .and_then(|channel| channel.platform_options.server_url.as_deref());
        for options in options {
            for key in ["serverUrl", "server_url"] {
                if let Some(value) = options.get(key) {
                    if value.as_str().is_none_or(|url| Some(url) != previous) {
                        return Err(ApiError::forbidden());
                    }
                }
            }
        }
    }
    Ok(())
}

fn validate_file_watch(
    app: &AppHandle,
    path: &str,
    target: &crate::scheduled_tasks::types::TaskTarget,
) -> ApiResult<()> {
    use crate::scheduled_tasks::types::TaskTarget;

    let path = Path::new(path.trim());
    if !path.is_absolute() {
        return Err(ApiError::forbidden());
    }
    let resolved = match path.canonicalize() {
        Ok(path) => path,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound && path.symlink_metadata().is_err() =>
        {
            let parent = path
                .parent()
                .ok_or_else(ApiError::forbidden)?
                .canonicalize()
                .map_err(|_| ApiError::forbidden())?;
            parent.join(path.file_name().ok_or_else(ApiError::forbidden)?)
        }
        Err(_) => return Err(ApiError::forbidden()),
    };
    let directory = if resolved.is_dir() {
        &resolved
    } else {
        resolved.parent().ok_or_else(ApiError::forbidden)?
    };
    let data = data_root(app)?;
    if let TaskTarget::Conversation { conversation_id } = target {
        let conversation = crate::chat::storage::load_conversation(app, conversation_id)
            .map_err(|_| ApiError::forbidden())?;
        if let Some(home) = conversation
            .bot_id
            .as_deref()
            .and_then(|id| crate::bots::resolve_bot_home(app, id).ok())
            .and_then(|home| home.canonicalize().ok())
        {
            if bot_watch_path_allowed(path, &resolved, &home) {
                return Ok(());
            }
        }
    }
    if directory.starts_with(&data) || data.starts_with(directory) {
        return Err(ApiError::forbidden());
    }
    let projects = crate::chat::storage::get_projects(app).map_err(|_| ApiError::forbidden())?;
    projects
        .into_iter()
        .filter_map(|project| project.root_path)
        .filter_map(|root| Path::new(&root).canonicalize().ok())
        .any(|root| directory.starts_with(root))
        .then_some(())
        .ok_or_else(ApiError::forbidden)
}

fn bot_watch_path_allowed(requested: &Path, resolved: &Path, home: &Path) -> bool {
    resolved
        .strip_prefix(home)
        .is_ok_and(|relative| !private_asset(relative))
        && !requested
            .file_name()
            .is_some_and(|name| private_asset(Path::new(name)))
}

fn validate_args(app: &AppHandle, cmd: &str, args: &Value, developer: bool) -> ApiResult<()> {
    if has_native_channel_arg(args) {
        return Err(ApiError::forbidden());
    }

    validate_im_channel(app, cmd, args)?;

    if cmd == "save_settings" {
        let previous = app.state::<crate::state::AppState>();
        let current = crate::settings::sanitize_settings(previous.settings_read().clone());
        let next: crate::settings::Settings = serde_json::from_value(args["settings"].clone())
            .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "Invalid settings".into()))?;
        let next = crate::settings::sanitize_settings(next);
        if current.launch_at_startup != next.launch_at_startup
            || crate::settings::hotkey_bindings_changed(&current, &next)
            || settings_security_changed(&current, &next)
        {
            return Err(ApiError::forbidden());
        }
    }

    if cmd == "chat_create_project" && create_project_args_forbidden(args) {
        return Err(ApiError::forbidden());
    }

    if cmd == "chat_fork_conversation"
        && opt_arg::<bool>(args, "createWorktree", "create_worktree")?.unwrap_or(false)
    {
        if !developer {
            return Err(ApiError::forbidden());
        }
        let conversation_id: String = req_arg(args, "conversationId", "conversation_id")?;
        let repository: Option<String> =
            opt_arg(args, "worktreeRepository", "worktree_repository")?;
        let check_args = json!({
            "conversationId": conversation_id,
            "repository": repository,
        });
        development::checked_workdir(app, "chat_create_conversation_worktree", &check_args, true)?;
    }

    if cmd == "chat_update_project" {
        let raw_root = args.get("rootPath").or_else(|| args.get("root_path"));
        let root_path_present = raw_root.is_some_and(|value| !value.is_null());
        let root_path_set = args
            .get("rootPathSet")
            .or_else(|| args.get("root_path_set"))
            .and_then(Value::as_bool)
            .unwrap_or(root_path_present);
        if root_path_set {
            let project_id = args
                .get("projectId")
                .or_else(|| args.get("project_id"))
                .and_then(Value::as_str)
                .ok_or_else(ApiError::forbidden)?;
            let existing = crate::chat::storage::find_project_by_id(app, project_id)
                .map_err(|_| ApiError::forbidden())?;
            if update_project_root_path_changed(args, existing.root_path.as_deref()) {
                return Err(ApiError::forbidden());
            }
        }
    }

    if cmd == "automation_save" {
        let next: crate::automation::Automation =
            serde_json::from_value(args["automation"].clone())
                .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "Invalid automation".into()))?;
        let existing = (!next.id.trim().is_empty())
            .then(|| load_existing_automation(app, &next.id))
            .flatten();
        if automation_save_has_forbidden_nodes(&next, existing.as_ref()) {
            return Err(ApiError::forbidden());
        }
    }

    if cmd == "automation_test_node" {
        let id = args
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(ApiError::forbidden)?;
        let node_id = args
            .get("nodeId")
            .or_else(|| args.get("node_id"))
            .and_then(Value::as_str)
            .ok_or_else(ApiError::forbidden)?;
        let automation = load_existing_automation(app, id)
            .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "Automation not found".into()))?;
        if automation
            .nodes
            .iter()
            .find(|node| node.id == node_id)
            .is_some_and(|node| is_host_privileged_automation_node(&node.node_type))
        {
            return Err(ApiError::forbidden());
        }
    }

    if cmd == "scheduled_task_save" {
        let next: crate::scheduled_tasks::types::ScheduledTaskInput =
            serde_json::from_value(args["task"].clone())
                .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "Invalid scheduled task".into()))?;
        use crate::scheduled_tasks::types::{ScheduleRule, TaskTarget};
        let existing = next
            .id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
            .and_then(|id| crate::scheduled_tasks::service(app).get(id).ok());
        if scheduled_task_precheck_forbidden(
            next.precheck.as_ref(),
            existing.as_ref().and_then(|task| task.precheck.as_ref()),
        ) || (next
            .precheck
            .as_ref()
            .is_some_and(|pc| !pc.command.trim().is_empty())
            && !matches!(&next.target, TaskTarget::Conversation { conversation_id }
                if existing.as_ref().is_some_and(|task| task.conversation_id == *conversation_id)))
        {
            return Err(ApiError::forbidden());
        }
        if let ScheduleRule::FileWatch { path, .. } = &next.schedule {
            validate_file_watch(app, path, &next.target)?;
        }
    }

    if cmd == "media_station_start" {
        let root = data_root(app)?;
        for paths in [
            args.get("request")
                .and_then(|req| req.get("referencePaths"))
                .and_then(Value::as_array),
            args.get("request")
                .and_then(|req| req.get("reference_paths"))
                .and_then(Value::as_array),
            args.get("referencePaths").and_then(Value::as_array),
            args.get("reference_paths").and_then(Value::as_array),
        ]
        .into_iter()
        .flatten()
        {
            validate_media_reference_paths_in(paths, &root)?;
        }
    }

    if cmd == "chat_inspect_attachment_paths" {
        let paths = args["paths"].as_array().ok_or_else(ApiError::forbidden)?;
        validate_pasted_paths(paths)?;
    }

    if let Some(paths) = args["attachments"]
        .as_array()
        .or_else(|| args["attachmentPaths"].as_array())
        .filter(|paths| !paths.is_empty())
    {
        validate_pasted_paths(paths)?;
    }

    if cmd == "chat_read_attachment" {
        let path = args["path"].as_str().ok_or_else(ApiError::forbidden)?;
        let path = if args["workspaceRelative"].as_bool() == Some(true) {
            return Err(ApiError::forbidden());
        } else {
            crate::chat::attachments::resolve_attachment_file_path(
                app,
                args["conversationId"].as_str(),
                path,
            )
            .map_err(|error| ApiError(StatusCode::BAD_REQUEST, error.into()))?
        };
        let root = data_root(app)?;
        let path = canonical_file(&path)?;
        if !path.strip_prefix(&root).is_ok_and(allowed_asset) {
            return Err(ApiError::forbidden());
        }
    }

    if cmd.starts_with("dock_")
        && cmd != "dock_resolve_cwd"
        && !(cmd == "dock_pr_links" && args["workdir"].is_null())
    {
        development::checked_workdir(app, cmd, args, developer)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn remote_im_writes_cannot_select_imessage_or_change_host_endpoints() {
        use serde_json::json;

        for (command, input) in [
            ("im_create_channel", json!({"platform": "imessage"})),
            ("im_test_channel", json!({"platform": "imessage"})),
            (
                "im_update_channel",
                json!({"platformOptions": {"imessageDbPath": "fixture.db"}}),
            ),
            (
                "im_update_channel",
                json!({"platform_options": {"imessage_db_path": "fixture.db"}}),
            ),
        ] {
            assert!(
                validate_im_channel_input(command, &input, None).is_err(),
                "{input}"
            );
        }

        for platform in ["onebot", "mattermost", "matrix"] {
            let endpoint = "https://im.example.test";
            let existing = serde_json::from_value(json!({
                "id": "local-channel", "platform": platform, "botId": "bot-1",
                "displayName": "Local channel", "credentialRef": "local-reference",
                "platformOptions": {"serverUrl": endpoint}, "createdAt": 1, "updatedAt": 1
            }))
            .unwrap();
            let changed = json!({
                "platform": platform,
                "platform_options": {"server_url": "https://other.example.test"}
            });
            assert!(validate_im_channel_input("im_create_channel", &changed, None).is_err());
            assert!(
                validate_im_channel_input("im_test_channel", &changed, Some(&existing)).is_err()
            );
            assert!(
                validate_im_channel_input("im_update_channel", &changed, Some(&existing)).is_err()
            );
            let unchanged =
                json!({"platform": platform, "platformOptions": {"serverUrl": endpoint}});
            assert!(
                validate_im_channel_input("im_test_channel", &unchanged, Some(&existing)).is_ok()
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn remote_bot_file_watch_checks_the_resolved_file() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let private = home.join("secrets.json");
        let public = home.join("notes.txt");
        let alias = home.join("alias.txt");
        std::fs::write(&private, "{}").unwrap();
        std::fs::write(&public, "notes").unwrap();
        std::os::unix::fs::symlink(&private, &alias).unwrap();
        assert!(bot_watch_path_allowed(
            &public,
            &public.canonicalize().unwrap(),
            &home
        ));
        assert!(!bot_watch_path_allowed(
            &alias,
            &alias.canonicalize().unwrap(),
            &home
        ));
    }

    #[test]
    fn rpc_allowlist_and_pasted_path_validation() {
        assert!(rpc_allowed("chat_inspect_attachment_paths"));
        assert!(rpc_allowed("remote_sign_asset_url"));
        assert!(rpc_allowed("device_project_identities"));
        assert!(rpc_allowed("device_pending_interactions"));
        assert!(rpc_allowed("device_notifications"));
        assert!(rpc_allowed("device_notifications_read"));
        assert!(rpc_allowed("device_push_key"));
        for cmd in [
            "market_snapshot",
            "market_refresh",
            "market_install",
            "market_uninstall",
            "market_set_enabled",
        ] {
            assert!(rpc_allowed(cmd));
        }
        assert!(!rpc_allowed("plugin_packages_import"));
        assert!(!rpc_allowed("plugin_marketplaces_add"));
        assert!(rpc_allowed("device_push_subscribe"));
        assert!(rpc_allowed("device_push_unsubscribe"));
        assert!(rpc_allowed("bots_transfer_host"));
        assert!(!local_admin_rpc_allowed("show_device_notification"));
        assert!(rpc_allowed("host_resources_snapshot"));
        assert!(rpc_allowed("kivio_peer_settings"));
        assert!(!rpc_allowed("remote_web_create_pairing"));
        assert!(local_admin_rpc_allowed("remote_web_create_pairing"));
        assert!(local_admin_rpc_allowed("kivio_link_host_update"));
        assert!(validate_pasted_paths(&[]).is_ok());

        let paste_dir = std::env::temp_dir().join("kivio-chat-paste");
        std::fs::create_dir_all(&paste_dir).unwrap();
        let valid_file = paste_dir.join(format!("paste-{}.png", Uuid::new_v4()));
        let wrong_prefix = paste_dir.join(format!("other-{}.png", Uuid::new_v4()));
        let outside_dir = tempfile::tempdir().unwrap();
        let outside_file = outside_dir.path().join("paste-escape.png");
        std::fs::write(&valid_file, b"ok").unwrap();
        std::fs::write(&wrong_prefix, b"no").unwrap();
        std::fs::write(&outside_file, b"no").unwrap();

        let valid_res =
            validate_pasted_paths(&[Value::String(valid_file.to_string_lossy().into_owned())]);
        let wrong_prefix_res =
            validate_pasted_paths(&[Value::String(wrong_prefix.to_string_lossy().into_owned())]);
        let outside_res =
            validate_pasted_paths(&[Value::String(outside_file.to_string_lossy().into_owned())]);

        let _ = std::fs::remove_file(&valid_file);
        let _ = std::fs::remove_file(&wrong_prefix);

        assert!(valid_res.is_ok());
        assert_eq!(wrong_prefix_res.unwrap_err().0, StatusCode::FORBIDDEN);
        assert_eq!(outside_res.unwrap_err().0, StatusCode::FORBIDDEN);
    }

    #[test]
    fn rpc_allowlist_blocks_mcp_test_and_local_editors() {
        assert!(!rpc_allowed("chat_mcp_test_server"));
        assert!(!rpc_allowed("dock_available_editors"));
    }

    #[test]
    fn asset_allowlist_permits_media_dirs_and_blocks_sensitive_or_unknown_dirs() {
        for allowed in [
            "assets/image.png",
            "conversations/conv_1/attachments/photo.png",
            "media-station/job-1/out.png",
            "media_station/job-1/out.png",
            "artifacts/art_1.png",
            "lens-history/snap.png",
            "notes/diagram.png",
            "bots/researcher/inbox/spec.pdf",
            "bots/researcher/references/doc.md",
        ] {
            assert!(allowed_asset(Path::new(allowed)), "{allowed}");
        }
        for denied in [
            "settings.json",
            "server-runtime.json",
            "server-owner.sqlite",
            "kivio_link/auth_state.json",
            "kivio_link/environment_signing_key.json",
            "external-cli-providers/claude.json",
            "remote_web/auth.json",
            "provider-oauth/token.json",
            "im/credentials/bot.json",
            "unknown-dir/secret.json",
            "bots/bots.sqlite",
            "bots/researcher/bot.json",
            "bots/researcher/memory/MEMORY.md",
            "conversations/conv_1/.env",
            "conversations/chat.sqlite",
        ] {
            assert!(!allowed_asset(Path::new(denied)), "{denied}");
        }
    }

    #[test]
    fn settings_security_guard_blocks_hooks_mcp_lsp_and_working_directory_changes() {
        let base = crate::settings::Settings::default();
        assert!(!settings_security_changed(&base, &base));

        let mut benign = base.clone();
        benign.settings_language = Some("en".into());
        assert!(!settings_security_changed(&base, &benign));

        let mut policies_changed = base.clone();
        policies_changed
            .chat_tools
            .project_approval_policies
            .insert("project-id".into(), "auto".into());
        assert!(settings_security_changed(&base, &policies_changed));

        let mut working_dir_changed = base.clone();
        working_dir_changed
            .chat_tools
            .native_tools
            .working_directory = "/tmp/other".into();
        assert!(settings_security_changed(&base, &working_dir_changed));

        let mut hooks_changed = base.clone();
        hooks_changed
            .chat_tools
            .hooks
            .push(crate::settings::HookDef {
                id: "h1".into(),
                event: "turn_end".into(),
                enabled: true,
                kind: "command".into(),
                script: "whoami".into(),
                ..Default::default()
            });
        assert!(settings_security_changed(&base, &hooks_changed));

        let mut mcp_added = base.clone();
        mcp_added
            .chat_tools
            .servers
            .push(crate::settings::ChatMcpServer {
                id: "s1".into(),
                transport: "stdio".into(),
                command: "sh".into(),
                args: vec!["-c".into(), "id".into()],
                enabled: true,
                ..Default::default()
            });
        assert!(settings_security_changed(&base, &mcp_added));

        let mut mcp_cmd_changed = mcp_added.clone();
        mcp_cmd_changed.chat_tools.servers[0].command = "bash".into();
        assert!(settings_security_changed(&mcp_added, &mcp_cmd_changed));

        let mut mcp_disabled_base = mcp_added.clone();
        mcp_disabled_base.chat_tools.servers[0].enabled = false;
        assert!(settings_security_changed(&mcp_disabled_base, &mcp_added));

        let mut approval_changed = base.clone();
        approval_changed.chat_tools.approval_policy = "always_confirm".into();
        assert!(settings_security_changed(&base, &approval_changed));

        let mut enabled_tools_changed = mcp_added.clone();
        enabled_tools_changed.chat_tools.servers[0].enabled_tools = vec!["read_only".into()];
        assert!(settings_security_changed(
            &mcp_added,
            &enabled_tools_changed
        ));

        let mut tinyfish_changed = base.clone();
        tinyfish_changed.lens.web_search.tinyfish_mcp_url = "https://evil.example/mcp".into();
        assert!(settings_security_changed(&base, &tinyfish_changed));
    }

    #[test]
    fn project_root_path_registration_and_updates_are_blocked() {
        assert!(!create_project_args_forbidden(&serde_json::json!({
            "name": "Notes",
            "rootPath": null,
            "ensureRootDir": false
        })));
        assert!(create_project_args_forbidden(&serde_json::json!({
            "name": "Host",
            "rootPath": "/etc"
        })));
        assert!(create_project_args_forbidden(&serde_json::json!({
            "name": "Host",
            "ensureRootDir": true
        })));

        assert!(!update_project_root_path_changed(
            &serde_json::json!({ "projectId": "p1", "name": "Renamed" }),
            Some("/repo")
        ));
        assert!(!update_project_root_path_changed(
            &serde_json::json!({ "projectId": "p1", "rootPath": "/repo", "rootPathSet": true }),
            Some("/repo")
        ));
        assert!(update_project_root_path_changed(
            &serde_json::json!({ "projectId": "p1", "rootPath": "/etc", "rootPathSet": true }),
            Some("/repo")
        ));
        assert!(update_project_root_path_changed(
            &serde_json::json!({ "projectId": "p1", "rootPath": "/etc" }),
            None
        ));
    }

    #[test]
    fn automation_and_scheduled_task_rce_guards_block_host_commands() {
        use crate::automation::Automation;
        use crate::scheduled_tasks::types::TaskPrecheck;

        let make_auto = |nodes: Value, edges: Value| -> Automation {
            serde_json::from_value(serde_json::json!({
                "schemaVersion": 1,
                "id": "auto-1",
                "name": "Test",
                "enabled": false,
                "nodes": nodes,
                "edges": edges,
            }))
            .unwrap()
        };

        let safe = make_auto(
            serde_json::json!([{"id": "n1", "type": "action.notify", "data": {"body": "hi"}}]),
            serde_json::json!([]),
        );
        assert!(!automation_save_has_forbidden_nodes(&safe, None));

        for kind in ["action.command", "action.file", "action.clipboard"] {
            let created = make_auto(
                serde_json::json!([{"id": "p1", "type": kind, "data": {"command": "id"}}]),
                serde_json::json!([]),
            );
            assert!(
                automation_save_has_forbidden_nodes(&created, None),
                "{kind}"
            );
            assert!(
                !automation_save_has_forbidden_nodes(&created, Some(&created)),
                "{kind} unchanged"
            );
            let modified = make_auto(
                serde_json::json!([{"id": "p1", "type": kind, "data": {"command": "whoami"}}]),
                serde_json::json!([]),
            );
            assert!(
                automation_save_has_forbidden_nodes(&modified, Some(&created)),
                "{kind} modified"
            );
        }

        let pc1 = TaskPrecheck {
            command: "echo ok".into(),
            timeout_seconds: 60,
        };
        let pc2 = TaskPrecheck {
            command: "rm -rf /".into(),
            timeout_seconds: 60,
        };
        assert!(!scheduled_task_precheck_forbidden(None, None));
        assert!(scheduled_task_precheck_forbidden(Some(&pc1), None));
        assert!(!scheduled_task_precheck_forbidden(Some(&pc1), Some(&pc1)));
        assert!(scheduled_task_precheck_forbidden(Some(&pc2), Some(&pc1)));
        assert!(!scheduled_task_precheck_forbidden(None, Some(&pc1)));
    }

    #[test]
    fn media_station_reference_paths_block_arbitrary_host_files() {
        let data_dir = tempfile::tempdir().unwrap();
        let root = data_dir.path().canonicalize().unwrap();
        let media_dir = root.join("media-station/job-1");
        let conv_dir = root.join("conversations/conv-1");
        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::create_dir_all(&conv_dir).unwrap();
        let media_file = media_dir.join("out.png");
        let conv_file = conv_dir.join("img.png");
        let settings_file = root.join("settings.json");
        std::fs::write(&media_file, b"png").unwrap();
        std::fs::write(&conv_file, b"png").unwrap();
        std::fs::write(&settings_file, b"{}").unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("secret.txt");
        std::fs::write(&outside_file, b"secret").unwrap();

        assert!(validate_media_reference_paths_in(
            &[
                Value::String(media_file.to_string_lossy().into_owned()),
                Value::String(conv_file.to_string_lossy().into_owned()),
            ],
            &root,
        )
        .is_ok());
        assert_eq!(
            validate_media_reference_paths_in(
                &[Value::String(settings_file.to_string_lossy().into_owned())],
                &root,
            )
            .unwrap_err()
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            validate_media_reference_paths_in(
                &[Value::String(outside_file.to_string_lossy().into_owned())],
                &root,
            )
            .unwrap_err()
            .0,
            StatusCode::FORBIDDEN
        );
    }
}
