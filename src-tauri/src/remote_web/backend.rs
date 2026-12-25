use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::host::{AppHandle, Listener, Manager, Runtime};
use axum::http::StatusCode;
use serde::Serialize;
use serde_json::{json, Value};

pub(super) mod development;

use crate::kivio_link::auth::AuthenticatedEnvironmentSession;
use crate::kivio_link::shell::{
    build_trimmed_shell_snapshot, ShellAggregateChange, ShellAggregateKind, ShellConversationRow,
    ShellResolvedChangeRow, ShellSnapshot,
};
use kivio_remote::remote_web::backend::{
    ok_body, ok_result, opt_arg, req_arg, run_blocking, vec_arg, ChangedRows, DevViteConfig,
    FrontendAsset, ReceiptReconcileKind,
};
pub(super) use kivio_remote::remote_web::backend::{
    resolve_changes, ApiError, ApiResult, BoxFuture, EventHandler, RemoteBackend, RpcBody, Unlisten,
};
use kivio_remote::remote_web::policy::{
    allowed_asset, authorize_rpc_command, bot_watch_path_allowed, canonical_file,
    has_native_channel_arg, is_host_privileged_automation_node,
    scheduled_task_precheck_forbidden_raw, validate_create_project_args_for_tier,
    validate_im_channel_json_for_tier, validate_media_reference_paths_in, validate_pasted_paths,
    validate_project_root_path, validate_settings_change, validate_update_project_args_for_tier,
    DevelopmentCommand, SessionTier,
};
use kivio_remote::remote_web::server::receipt_unavailable;

pub(super) struct HostBackend(pub AppHandle);

async fn shell_conversations(
    app: &AppHandle,
    ids: Option<HashSet<String>>,
    include_archived: bool,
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
            .filter(|item| {
                (include_archived || !item.archived)
                    && !kivio_host_core::shell::is_bot_group_seat_conversation_id(&item.id)
            })
            .map(|item| super::build_shell_row_for_item(&app, item, &pins))
            .collect())
    })
    .await
}

fn shell_value(row: impl Serialize) -> ApiResult<Value> {
    serde_json::to_value(row).map_err(|_| ApiError::internal())
}

impl RemoteBackend for HostBackend {
    fn rpc<'a>(
        &'a self,
        cmd: String,
        args: Value,
        session: &'a AuthenticatedEnvironmentSession,
        reserved_creation_id: Option<String>,
    ) -> BoxFuture<'a, ApiResult<RpcBody>> {
        Box::pin(async move {
            if has_native_channel_arg(&args) {
                return Err(ApiError::policy_denied(
                    "Native IPC channel arguments are not permitted in Remote Web",
                ));
            }
            authorize_rpc_command(&cmd, session)?;

            let app = self.0.clone();
            let tier = SessionTier::from_session(session);
            if cmd == "bots_transfer_host" {
                let caller = (tier != SessionTier::LocalAdmin).then_some(session.session_id);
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
                if args["nativeUnifiedPush"].as_bool() == Some(true)
                    && (session.subject != crate::kivio_link::auth::SUBJECT_CLOUD_CONNECT
                        || session.proof_key_thumbprint.is_none())
                {
                    return Err(ApiError::policy_denied(
                        "Native UnifiedPush registration requires a verified Kivio Link device session",
                    ));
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
            if let Some(command) = DevelopmentCommand::parse(&cmd) {
                return development::dispatch(command, app, session, &cmd, args).await;
            }
            if tier != SessionTier::LocalAdmin {
                let app_check = app.clone();
                let cmd_check = cmd.clone();
                let args_check = args.clone();
                run_blocking(move || validate_args(&app_check, &cmd_check, &args_check, tier))
                    .await?;
            }

            // Check registered extension handlers first (e.g. peer-handoff RPC extensions).
            if let Some(gateway) = app.try_state::<Arc<super::RemoteWebGateway>>() {
                if let Some(handler_fut) = gateway.try_dispatch_extension_rpc(&cmd, &args) {
                    return match handler_fut.await {
                        Ok(val) => ok_body(val),
                        Err(err) => Err(ApiError::new(StatusCode::BAD_REQUEST, Value::String(err))),
                    };
                }
            }

            dispatch_direct_rust_command(app, &cmd, args, reserved_creation_id).await
        })
    }

    fn listen(&self, event: &str, handler: EventHandler) -> Unlisten {
        listen_event(&self.0, event, handler)
    }

    fn report_viewing(&self, connection_key: &str, conversation_id: Option<&str>) {
        crate::chat::notification_viewing::report_remote_view(connection_key, conversation_id);
    }

    fn build_shell_snapshot<'a>(
        &'a self,
        snapshot_sequence: u64,
        omit_idle_subagents: bool,
        omit_older_settled: bool,
    ) -> BoxFuture<'a, ApiResult<ShellSnapshot>> {
        Box::pin(async move {
            let app = self.0.clone();
            let all_threads = shell_conversations(&app, None, true).await?;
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
        })
    }

    fn shell_lineage_rows<'a>(
        &'a self,
        woken_id: &'a str,
    ) -> BoxFuture<'a, ApiResult<Vec<ShellConversationRow>>> {
        Box::pin(async move {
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
            shell_conversations(&self.0, Some(ids), false).await
        })
    }

    fn resolve_shell_change_rows<'a>(
        &'a self,
        changes: &'a [ShellAggregateChange],
    ) -> BoxFuture<'a, ApiResult<Option<Vec<ShellResolvedChangeRow>>>> {
        Box::pin(async move {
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
                for row in shell_conversations(&self.0, Some(ids), true).await? {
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
                        let sets = crate::chat::storage::get_sets(&app)
                            .map_err(|_| ApiError::internal())?;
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
        })
    }

    fn reconcile_receipt<'a>(
        &'a self,
        kind: ReceiptReconcileKind<'a>,
    ) -> BoxFuture<'a, ApiResult<String>> {
        let app = self.0.clone();
        Box::pin(async move {
            match kind {
                ReceiptReconcileKind::MarketSnapshot => crate::market::market_snapshot(app)
                    .await
                    .map(|value| value.to_string())
                    .map_err(|_| receipt_unavailable()),
                ReceiptReconcileKind::ScheduledTaskRun { run_id, task_id } => {
                    let run_id = run_id.to_owned();
                    let task_id = task_id.to_owned();
                    tokio::task::spawn_blocking(move || {
                        let tasks = app
                            .try_state::<crate::scheduled_tasks::ScheduledTasks>()
                            .ok_or_else(receipt_unavailable)?;
                        let runs = tasks.runs(&task_id).map_err(|_| receipt_unavailable())?;
                        let run = runs
                            .into_iter()
                            .find(|r| r.id == run_id && r.task_id == task_id)
                            .ok_or_else(receipt_unavailable)?;
                        serde_json::to_string(&run).map_err(|_| ApiError::internal())
                    })
                    .await
                    .map_err(|_| receipt_unavailable())?
                }
                ReceiptReconcileKind::Conversation {
                    conversation_id,
                    user_message_id,
                    has_sequence,
                } => {
                    let mut conversation = crate::chat::repository::repository(&app)
                        .get(&app, conversation_id)
                        .await
                        .map_err(|_| receipt_unavailable())?;
                    if conversation.id != conversation_id {
                        return Err(receipt_unavailable());
                    }
                    if let Some(input) = user_message_id {
                        if !conversation
                            .messages
                            .iter()
                            .any(|m| m.id == input && m.role == "user")
                        {
                            return Err(receipt_unavailable());
                        }
                        if !has_sequence {
                            return Err(ApiError::new(
                                StatusCode::CONFLICT,
                                Value::String(
                                    "消息已保存，请在原对话确认执行状态，勿重复发送。".into(),
                                ),
                            ));
                        }
                    }
                    crate::chat::commands::catalog::strip_transcripts_for_frontend(
                        &mut conversation,
                    );
                    let body = json!({
                        "success": true,
                        "conversation": conversation,
                        "reconciled": true,
                    });
                    Ok(body.to_string())
                }
            }
        })
    }

    fn allowed_workspace_roots(&self) -> Vec<PathBuf> {
        crate::chat::storage::get_projects(&self.0)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|project| project.root_path)
            .filter(|path| !path.trim().is_empty())
            .map(PathBuf::from)
            .collect()
    }

    fn serve_html_preview<'a>(
        &'a self,
        request: axum::http::Request<Vec<u8>>,
    ) -> BoxFuture<'a, ApiResult<axum::http::Response<Vec<u8>>>> {
        let app = self.0.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || crate::html_preview::serve(&app, request))
                .await
                .map_err(|_| ApiError::internal())
        })
    }

    fn paired_bot_transfer<'a>(&'a self, payload: Value) -> BoxFuture<'a, ApiResult<Value>> {
        let app = self.0.clone();
        Box::pin(async move {
            crate::bots::remote::paired::exchange(&app, payload)
                .await
                .map_err(|_| ApiError::forbidden())
        })
    }

    fn supports_workspace_watch(&self) -> bool {
        true
    }

    fn resolve_workspace_workdir(&self, workdir: &str, developer: bool) -> Option<PathBuf> {
        development::checked_workdir(
            &self.0,
            "dock_fs_list",
            &json!({ "workdir": workdir }),
            developer,
        )
        .ok()
        .map(PathBuf::from)
    }

    fn is_desktop_dev_host(&self) -> bool {
        self.0.is_desktop() && crate::host::is_dev()
    }

    fn resolve_frontend_asset<'a>(
        &'a self,
        relative: &'a str,
        has_dist_file: bool,
    ) -> BoxFuture<'a, Result<Option<FrontendAsset>, StatusCode>> {
        let app = self.0.clone();
        Box::pin(async move {
            if app.is_desktop() {
                if !crate::host::is_dev() || has_dist_file {
                    if let Some(asset) = app.desktop_asset(relative) {
                        if !super::server::looks_like_html(&asset.bytes)
                            || relative.ends_with(".html")
                        {
                            return Ok(Some(FrontendAsset {
                                bytes: asset.bytes,
                                mime_type: asset.mime_type,
                            }));
                        }
                    }
                }
                return Ok(None);
            }
            let name = relative.to_owned();
            let asset =
                tokio::task::spawn_blocking(move || crate::host::embedded_frontend_asset(&name))
                    .await
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            Ok(asset.map(|bytes| {
                let mime = mime_guess::from_path(relative).first_or_octet_stream();
                FrontendAsset {
                    bytes,
                    mime_type: mime.as_ref().to_owned(),
                }
            }))
        })
    }

    fn dev_vite_config(&self) -> Option<DevViteConfig> {
        #[cfg(all(debug_assertions, feature = "desktop"))]
        if self.0.is_desktop() {
            return Some(DevViteConfig {
                project_root: Path::new(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .expect("repository root")
                    .to_path_buf(),
                vite_addr: super::server::DEFAULT_VITE_ADDR.to_owned(),
            });
        }
        None
    }

    fn debug_dist_dir(&self) -> Option<PathBuf> {
        #[cfg(all(debug_assertions, feature = "desktop"))]
        {
            Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("../dist"))
        }
        #[cfg(not(all(debug_assertions, feature = "desktop")))]
        {
            None
        }
    }

    fn package_version(&self) -> String {
        self.0.package_version()
    }

    fn data_root(&self) -> Option<ApiResult<PathBuf>> {
        Some(data_root(&self.0))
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
                        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e))?
                        .ok_or_else(|| {
                            ApiError::new(StatusCode::CONFLICT, "Run already finished")
                        })?;
                if let Some(warning) = outcome.warning {
                    return ok_body(json!({"success": true, "warning": warning}));
                }
            } else {
                let granted = req_arg::<bool>(&args, "granted", "granted")?;
                state
                    .chat_interactions()
                    .respond_matching_consent(&conversation, &run, granted)
                    .map_err(|e| ApiError::new(StatusCode::CONFLICT, e))?;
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
                opt_arg(&args, "markViewed", "mark_viewed")?,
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
        "chat_mark_conversation_viewed" => ok_result(
            crate::chat::commands::catalog::chat_mark_conversation_viewed(
                app,
                req_arg(&args, "conversationId", "conversation_id")?,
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
                return Err(ApiError::policy_denied(
                    "MCP server is disabled or ineligible for runtime tool inspection",
                ));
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
        "bot_group_rooms_list" => {
            run_blocking(move || ok_result(crate::bots::commands::bot_group_rooms_list(app))).await
        }
        "bot_group_room_page" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bot_group_room_page(
                    app,
                    req_arg(&args, "groupId", "group_id")?,
                    opt_arg(&args, "threadId", "thread_id")?,
                    opt_arg(&args, "beforeSequence", "before_sequence")?,
                    opt_arg(&args, "limit", "limit")?,
                ))
            })
            .await
        }
        "bot_group_room_create" => ok_result(
            crate::bots::commands::bot_group_room_create(app, req_arg(&args, "input", "input")?)
                .await,
        ),
        "bot_group_room_update" => ok_result(
            crate::bots::commands::bot_group_room_update(app, req_arg(&args, "input", "input")?)
                .await,
        ),
        "bot_group_rooms_reorder" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bot_group_rooms_reorder(
                    app,
                    req_arg(&args, "orderedIds", "ordered_ids")?,
                ))
            })
            .await
        }
        "bot_group_room_delete" => ok_result(
            crate::bots::commands::bot_group_room_delete(
                app,
                req_arg(&args, "groupId", "group_id")?,
            )
            .await,
        ),
        "bot_group_room_send" => ok_result(
            crate::bots::commands::bot_group_room_send(app, req_arg(&args, "input", "input")?)
                .await,
        ),
        "bot_group_room_stop" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bot_group_room_stop(
                    app,
                    req_arg(&args, "groupId", "group_id")?,
                    opt_arg(&args, "threadId", "thread_id")?,
                    opt_arg(&args, "botId", "bot_id")?,
                ))
            })
            .await
        }
        "bot_group_room_continue" => ok_result(
            crate::bots::commands::bot_group_room_continue(
                app,
                req_arg(&args, "groupId", "group_id")?,
                req_arg(&args, "messageId", "message_id")?,
            )
            .await,
        ),
        "bot_group_thread_create" => ok_result(
            crate::bots::commands::bot_group_thread_create(
                app,
                req_arg(&args, "groupId", "group_id")?,
                opt_arg(&args, "title", "title")?,
            )
            .await,
        ),
        "bot_group_thread_rename" => {
            run_blocking(move || {
                ok_result(crate::bots::commands::bot_group_thread_rename(
                    app,
                    req_arg(&args, "groupId", "group_id")?,
                    req_arg(&args, "threadId", "thread_id")?,
                    req_arg(&args, "title", "title")?,
                ))
            })
            .await
        }
        "bot_group_thread_delete" => ok_result(
            crate::bots::commands::bot_group_thread_delete(
                app,
                req_arg(&args, "groupId", "group_id")?,
                req_arg(&args, "threadId", "thread_id")?,
            )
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
        .map_err(|error| ApiError::new(StatusCode::BAD_REQUEST, error)),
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
        | "kivio_peer_handoff" => Err(ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            format!("Peer extension command `{cmd}` is not registered on this host"),
        )),

        _ => Err(ApiError::policy_denied(format!(
            "Command `{cmd}` is not dispatched over Remote Web RPC"
        ))),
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

pub(super) fn data_root(app: &AppHandle) -> ApiResult<PathBuf> {
    app.path()
        .app_data_dir()
        .map_err(|_| ApiError::internal())?
        .canonicalize()
        .map_err(|_| ApiError::internal())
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
    scheduled_task_precheck_forbidden_raw(
        next.map(|item| (item.command.as_str(), item.timeout_seconds)),
        existing.map(|item| (item.command.as_str(), item.timeout_seconds)),
    )
}

fn validate_im_channel(
    app: &AppHandle,
    cmd: &str,
    args: &Value,
    tier: SessionTier,
) -> ApiResult<()> {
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
                .map_err(|_| ApiError::policy_denied("Unable to inspect stored IM channel"))
        })
        .transpose()?
        .flatten()
    } else {
        None
    };
    validate_im_channel_json_for_tier(
        cmd,
        input,
        existing.as_ref().map(|c| c.platform.as_str()),
        existing
            .as_ref()
            .and_then(|c| c.platform_options.server_url.as_deref()),
        tier,
    )
}

fn validate_file_watch(
    app: &AppHandle,
    path: &str,
    target: &crate::scheduled_tasks::types::TaskTarget,
) -> ApiResult<()> {
    use crate::scheduled_tasks::types::TaskTarget;
    use std::path::Component;

    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(ApiError::policy_denied("File watch path cannot be empty"));
    }
    let raw_path = Path::new(trimmed);
    let candidate_owned: PathBuf = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        if raw_path.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::Prefix(_) | Component::RootDir
            )
        }) {
            return Err(ApiError::policy_denied(
                "Relative file watch path cannot contain parent traversal or drive prefixes",
            ));
        }
        // Resolve relative watch paths (such as Bot default `"inbox"`) against the
        // target conversation's bot home or bound project root, matching `watch.rs`.
        let base = match target {
            TaskTarget::Conversation { conversation_id } => {
                let conversation = crate::chat::storage::load_conversation(app, conversation_id)
                    .map_err(|_| ApiError::policy_denied("Target conversation cannot be loaded"))?;
                if let Some(home) = conversation
                    .bot_id
                    .as_deref()
                    .and_then(|id| crate::bots::resolve_bot_home(app, id).ok())
                {
                    home
                } else if let Some(project_root) = conversation
                    .project_id
                    .as_deref()
                    .and_then(|pid| {
                        crate::chat::storage::get_projects(app)
                            .ok()
                            .and_then(|projects| {
                                projects
                                    .into_iter()
                                    .find(|p| p.id == pid)
                                    .and_then(|p| p.root_path)
                            })
                    })
                    .filter(|r| !r.trim().is_empty())
                {
                    PathBuf::from(project_root)
                } else {
                    return Err(ApiError::policy_denied(
                        "Relative file watch path requires a target bot or project conversation",
                    ));
                }
            }
            TaskTarget::NewConversation { project_id, .. } => {
                if let Some(project_root) = project_id
                    .as_deref()
                    .and_then(|pid| {
                        crate::chat::storage::get_projects(app)
                            .ok()
                            .and_then(|projects| {
                                projects
                                    .into_iter()
                                    .find(|p| p.id == pid)
                                    .and_then(|p| p.root_path)
                            })
                    })
                    .filter(|r| !r.trim().is_empty())
                {
                    PathBuf::from(project_root)
                } else {
                    return Err(ApiError::policy_denied(
                        "File watch path must be absolute when creating a new conversation without a bound project",
                    ));
                }
            }
        };
        base.join(raw_path)
    };
    let path = candidate_owned.as_path();
    let resolved = match path.canonicalize() {
        Ok(path) => path,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound && path.symlink_metadata().is_err() =>
        {
            let parent = path
                .parent()
                .ok_or_else(|| ApiError::policy_denied("File watch path has no parent directory"))?
                .canonicalize()
                .map_err(|_| {
                    ApiError::policy_denied("File watch parent directory cannot be resolved")
                })?;
            parent.join(
                path.file_name()
                    .ok_or_else(|| ApiError::policy_denied("File watch path has no file name"))?,
            )
        }
        Err(_) => {
            return Err(ApiError::policy_denied(
                "File watch path cannot be resolved",
            ))
        }
    };
    let directory = if resolved.is_dir() {
        &resolved
    } else {
        resolved
            .parent()
            .ok_or_else(|| ApiError::policy_denied("File watch directory cannot be resolved"))?
    };
    let data = data_root(app)?;
    if let TaskTarget::Conversation { conversation_id } = target {
        let conversation = crate::chat::storage::load_conversation(app, conversation_id)
            .map_err(|_| ApiError::policy_denied("Target conversation cannot be loaded"))?;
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
        return Err(ApiError::policy_denied(
            "File watch path cannot reside inside or enclose Kivio's application data directory",
        ));
    }
    let projects = crate::chat::storage::get_projects(app)
        .map_err(|_| ApiError::policy_denied("Registered projects unavailable for watch check"))?;
    projects
        .into_iter()
        .filter_map(|project| project.root_path)
        .filter_map(|root| Path::new(&root).canonicalize().ok())
        .any(|root| directory.starts_with(root))
        .then_some(())
        .ok_or_else(|| {
            ApiError::policy_denied("File watch path must stay inside a registered project")
        })
}

fn validate_args(app: &AppHandle, cmd: &str, args: &Value, tier: SessionTier) -> ApiResult<()> {
    if has_native_channel_arg(args) {
        return Err(ApiError::policy_denied(
            "Native IPC channel arguments are not permitted in Remote Web",
        ));
    }
    if tier == SessionTier::LocalAdmin {
        return Ok(());
    }

    validate_im_channel(app, cmd, args, tier)?;

    if cmd == "save_settings" {
        let previous = app.state::<crate::state::AppState>();
        let current = crate::settings::sanitize_settings(previous.settings_read().clone());
        let next: crate::settings::Settings = serde_json::from_value(args["settings"].clone())
            .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "Invalid settings"))?;
        let next = crate::settings::sanitize_settings(next);
        let root = data_root(app)?;
        validate_settings_change(&current, &next, tier, &root)?;
    }

    if cmd == "chat_create_project" {
        let root = data_root(app)?;
        validate_create_project_args_for_tier(args, tier, &root)?;
    }

    if cmd == "chat_update_conversation" {
        if let Some(next_dirs) = opt_arg::<Vec<crate::chat::AdditionalDirectory>>(
            args,
            "additionalDirectories",
            "additional_directories",
        )? {
            if !next_dirs.is_empty() {
                let conversation_id: String = req_arg(args, "conversationId", "conversation_id")?;
                let existing = crate::chat::storage::load_conversation(app, &conversation_id)
                    .map_err(|_| ApiError::policy_denied("Conversation not found"))?;
                let existing_paths: HashSet<&str> = existing
                    .additional_directories
                    .iter()
                    .map(|entry| entry.path.trim())
                    .collect();
                let adds_new = next_dirs
                    .iter()
                    .any(|entry| !existing_paths.contains(entry.path.trim()));
                if adds_new {
                    if !tier.is_full_device_or_admin() {
                        return Err(ApiError::requires_full_device(
                            "Adding or modifying conversation additional directories requires a verified full-device session",
                        ));
                    }
                    let root = data_root(app)?;
                    for entry in &next_dirs {
                        if !existing_paths.contains(entry.path.trim()) {
                            validate_project_root_path(Path::new(entry.path.trim()), &root)?;
                        }
                    }
                }
            }
        }
    }

    if cmd == "chat_fork_conversation"
        && opt_arg::<bool>(args, "createWorktree", "create_worktree")?.unwrap_or(false)
    {
        if !tier.is_full_device_or_admin() {
            return Err(ApiError::requires_full_device(
                "Creating a git worktree while forking a conversation requires a verified full-device session",
            ));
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
                .ok_or_else(|| ApiError::policy_denied("Missing projectId for project update"))?;
            let existing = crate::chat::storage::find_project_by_id(app, project_id)
                .map_err(|_| ApiError::policy_denied("Project not found"))?;
            let root = data_root(app)?;
            validate_update_project_args_for_tier(
                args,
                existing.root_path.as_deref(),
                tier,
                &root,
            )?;
        }
    }

    if cmd == "automation_save" && !tier.is_full_device_or_admin() {
        let next: crate::automation::Automation =
            serde_json::from_value(args["automation"].clone())
                .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "Invalid automation"))?;
        let existing = (!next.id.trim().is_empty())
            .then(|| load_existing_automation(app, &next.id))
            .flatten();
        if automation_save_has_forbidden_nodes(&next, existing.as_ref()) {
            return Err(ApiError::requires_full_device(
                "Creating or modifying host command, file, or clipboard automation nodes requires a verified full-device session",
            ));
        }
    }

    if cmd == "automation_test_node" && !tier.is_full_device_or_admin() {
        let id = args
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| ApiError::policy_denied("Missing automation id"))?;
        let node_id = args
            .get("nodeId")
            .or_else(|| args.get("node_id"))
            .and_then(Value::as_str)
            .ok_or_else(|| ApiError::policy_denied("Missing automation nodeId"))?;
        let automation = load_existing_automation(app, id)
            .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "Automation not found"))?;
        if automation
            .nodes
            .iter()
            .find(|node| node.id == node_id)
            .is_some_and(|node| is_host_privileged_automation_node(&node.node_type))
        {
            return Err(ApiError::requires_full_device(
                "Testing host command, file, or clipboard automation nodes requires a verified full-device session",
            ));
        }
    }

    if cmd == "scheduled_task_save" {
        let next: crate::scheduled_tasks::types::ScheduledTaskInput =
            serde_json::from_value(args["task"].clone())
                .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "Invalid scheduled task"))?;
        use crate::scheduled_tasks::types::{ScheduleRule, TaskTarget};
        if !tier.is_full_device_or_admin() {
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
                return Err(ApiError::requires_full_device(
                    "Configuring or modifying a scheduled task shell precheck requires a verified full-device session",
                ));
            }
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
        let paths = args["paths"]
            .as_array()
            .ok_or_else(|| ApiError::policy_denied("Attachment paths must be an array"))?;
        validate_pasted_paths(paths)?;
    }

    for key in ["attachments", "attachmentPaths", "attachment_paths"] {
        if let Some(paths) = args[key].as_array().filter(|paths| !paths.is_empty()) {
            validate_pasted_paths(paths)?;
        }
    }

    if cmd == "chat_read_attachment" {
        let path = args["path"]
            .as_str()
            .ok_or_else(|| ApiError::policy_denied("Attachment path must be a string"))?;
        let workspace_relative: Option<bool> =
            opt_arg(args, "workspaceRelative", "workspace_relative")?;
        let conversation_id: Option<String> = opt_arg(args, "conversationId", "conversation_id")?;
        let path = if workspace_relative == Some(true) {
            return Err(ApiError::policy_denied(
                "Workspace-relative attachment reads are not permitted in Remote Web",
            ));
        } else {
            crate::chat::attachments::resolve_attachment_file_path(
                app,
                conversation_id.as_deref(),
                path,
            )
            .map_err(|error| ApiError::new(StatusCode::BAD_REQUEST, error))?
        };
        let root = data_root(app)?;
        let path = canonical_file(&path)?;
        if !path.strip_prefix(&root).is_ok_and(allowed_asset) {
            return Err(ApiError::policy_denied(
                "Attachment path is outside permitted asset directories",
            ));
        }
    }

    if cmd == "test_web_search" {
        if let Some(image_path) =
            opt_arg::<String>(args, "imagePath", "image_path")?.filter(|p| !p.trim().is_empty())
        {
            validate_pasted_paths(&[Value::String(image_path)])?;
        }
        if !tier.is_full_device_or_admin() {
            let previous = app.state::<crate::state::AppState>();
            let current = previous.settings_read().lens.web_search.clone();
            let config: crate::settings::LensWebSearchConfig = req_arg(args, "config", "config")?;
            if config.tinyfish_mcp_url.trim() != current.tinyfish_mcp_url.trim()
                || config.exa_mcp_url.trim() != current.exa_mcp_url.trim()
                || serde_json::to_value(&config.tinyfish_mcp_auth).ok()
                    != serde_json::to_value(&current.tinyfish_mcp_auth).ok()
            {
                return Err(ApiError::requires_full_device(
                    "Testing custom web-search MCP endpoints requires a verified full-device session",
                ));
            }
        }
    }

    if cmd == "chat_skills_list" || cmd == "chat_skills_read" {
        let root = data_root(app)?;
        let is_registered_bot_home = |raw: &str| -> bool {
            let Ok(canon) = Path::new(raw).canonicalize() else {
                return false;
            };
            let Some(bots) = app.try_state::<crate::bots::Bots>() else {
                return false;
            };
            bots.store
                .list_bots()
                .into_iter()
                .filter_map(|bot| crate::bots::resolve_bot_home(app, &bot.id).ok())
                .filter_map(|home| home.canonicalize().ok())
                .any(|home| canon == home)
        };
        if let Some(project_cwd) =
            opt_arg::<String>(args, "projectCwd", "project_cwd")?.filter(|p| !p.trim().is_empty())
        {
            let trimmed = project_cwd.trim();
            if !is_registered_bot_home(trimmed) {
                if tier.is_full_device_or_admin() {
                    validate_project_root_path(Path::new(trimmed), &root)?;
                } else {
                    let cwd_args = serde_json::json!({ "workdir": trimmed });
                    development::checked_workdir(app, cmd, &cwd_args, false)?;
                }
            }
        }
        if cmd == "chat_skills_list" {
            if let Some(scan_paths) =
                opt_arg::<Vec<String>>(args, "skillScanPaths", "skill_scan_paths")?
                    .filter(|paths| !paths.is_empty())
            {
                let saved_paths: Vec<String> = app
                    .state::<crate::state::AppState>()
                    .settings_read()
                    .chat_tools
                    .skill_scan_paths
                    .clone();
                for raw in &scan_paths {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() || is_registered_bot_home(trimmed) {
                        continue;
                    }
                    if tier.is_full_device_or_admin() {
                        validate_project_root_path(Path::new(trimmed), &root)?;
                    } else if !saved_paths.iter().any(|s| s.trim() == trimmed) {
                        let cwd_args = serde_json::json!({ "workdir": trimmed });
                        development::checked_workdir(app, cmd, &cwd_args, false)?;
                    }
                }
            }
        }
    }

    if cmd.starts_with("dock_")
        && cmd != "dock_resolve_cwd"
        && !(cmd == "dock_pr_links" && args["workdir"].is_null())
    {
        development::checked_workdir(app, cmd, args, tier.is_full_device_or_admin())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
