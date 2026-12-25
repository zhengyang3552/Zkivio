//! Services used by both process entry points. Only the directory owner starts workers.
use crate::{
    api::shared_http_client,
    app_mcp, bots, chat, connectors, dock, extensions, external_agents,
    host::{self, Emitter, Manager},
    host_startup, im, kivio_link, network_proxy, offline_models, peer_handoff, rapidocr,
    remote_web, settings,
    state::AppState,
    usage,
};
use std::time::Duration;

pub(crate) fn ensure_async_runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: std::sync::LazyLock<tokio::runtime::Runtime> = std::sync::LazyLock::new(|| {
        let stack = cfg!(debug_assertions)
            .then(|| std::env::var("KIVIO_WORKER_STACK_BYTES").ok()?.parse().ok())
            .flatten()
            .unwrap_or(8 * 1024 * 1024);
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_stack_size(stack)
            .build()
            .expect("failed to build the async runtime")
    });
    &RUNTIME
}

pub(crate) fn load_runtime_settings(
    app: &host::AppHandle,
    owner: Option<&kivio_link::ownership::ServerOwnershipGuard>,
) -> Result<settings::Settings, String> {
    let settings = settings::load_settings(app);
    // Set the route before constructing HTTP clients or starting child processes.
    network_proxy::install(&settings.network_proxy);
    external_agents::overrides::sync_from_settings(&settings);
    if let Some(owner) = owner {
        owner.write_permit().check()?;
        if let Err(err) = chat::storage::sync_builtin_assistants(app) {
            eprintln!("Failed to sync built-in assistants: {err}");
        }
    }
    Ok(settings)
}

pub(crate) fn install_runtime(
    app: &host::AppHandle,
    settings: settings::Settings,
    usage_dir: std::path::PathBuf,
) {
    let offline_models = offline_models::OfflineModelManager::new(app, shared_http_client());
    app.manage(AppState::base(
        settings,
        usage_dir,
        shared_http_client(),
        #[cfg(all(feature = "desktop", target_os = "macos"))]
        app.desktop()
            .map(crate::macos_ocr::MacOcrClient::new)
            .unwrap_or_else(|_| crate::macos_ocr::MacOcrClient::headless()),
        offline_models.clone(),
        rapidocr::RapidOcrClient::new(offline_models),
    ));
    app.manage(chat::repository::ConversationRepository::default());
    app.manage(kivio_link::ClientTunnels::default());
    app.manage(chat::media_station::MediaStation::default());
    app.manage(connectors::OAuthFlows::default());
    app.manage(app_mcp::KivioServer::default());
    app.manage(std::sync::Arc::new(
        dock::watch::WorkspaceWatchService::new(app.clone()),
    ));
    app.manage(std::sync::Arc::new(
        dock::terminal::TerminalService::default(),
    ));

    // Reap idle CLI processes only after the session registry exists.
    let sweeper = app.clone();
    host::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(120)).await;
            let Some(state) = sweeper.try_state::<AppState>() else {
                break;
            };
            state.external_live_sessions().sweep_default_idle();
        }
    });
}

pub(crate) fn install_host_work<R: host::Runtime>(
    app: &host::AppHandle<R>,
    root: &std::path::Path,
    owner: Option<&kivio_link::ownership::ServerOwnershipGuard>,
) -> Result<(), String> {
    if let Some(work) = host_startup::HostWork::recover(root, owner)? {
        app.manage(work.tasks);
        app.manage(work.queue);
    }
    Ok(())
}

pub(crate) fn install_host_services(
    app: &host::AppHandle,
    root: &std::path::Path,
    owner: kivio_link::ownership::ServerOwnershipGuard,
    mode: &'static str,
) -> Result<std::sync::Arc<remote_web::RemoteWebGateway>, Box<dyn std::error::Error>> {
    let permit = owner.write_permit();
    permit.check()?;
    let monitor = permit.clone();
    let handle = app.clone();
    host::async_runtime::spawn(async move {
        if monitor.wait_for_loss().await {
            eprintln!("Lost Kivio data directory ownership. Stopping the host.");
            handle.exit(1);
        }
    });
    usage::start_price_refresh(app.clone());
    app.manage(bots::Bots::load(root.join("bots"))?);
    app.manage(im::ImGateway::load(root.join("im"))?);
    let gateway = std::sync::Arc::new(remote_web::RemoteWebGateway::load_owned(owner, mode)?);
    permit.check()?;
    app.manage(std::sync::Arc::clone(&gateway));
    wire_peer_handoff_into_gateway(app, &gateway);

    // The repository must exist before replay. Finish draft recovery before
    // starting workers or accepting sends on either desktop or daemon.
    permit.check()?;
    let failures = host::async_runtime::block_on(chat::draft_journal::recover_orphan_drafts(app))
        .map_err(std::io::Error::other)?;
    permit.check()?;
    app.manage(failures);
    if let Err(error) = chat::inbox::install(app, root, permit.clone()) {
        eprintln!("Device notifications unavailable: {error}");
    }
    let handle = app.clone();
    host::async_runtime::spawn(async move {
        if permit.check().is_err() {
            return;
        }
        if let Err(error) = chat::goal::pause_unfinished_after_restart(&handle).await {
            eprintln!("Failed to pause unfinished Goals after restart: {error}");
        }
    });
    Ok(gateway)
}

pub(crate) fn start_host_workers(app: &host::AppHandle) {
    crate::chat::sub_agent::delivery::install(app);
    crate::automation::spawn_scheduler(app.clone());
    crate::scheduled_tasks::spawn_scheduler(app.clone());
    crate::bots::tidy_up::spawn_scheduler(app.clone());
    app.state::<chat::orchestration_queue::OrchestrationQueue>()
        .resume(app);
    app.state::<app_mcp::KivioServer>().resume_developer(app);
    crate::bots::peer::spawn_delivery_worker(app.clone());
    crate::im::start_all(app);
    // MCP 持久连接空闲回收 + HTTP 保活：每 60s 扫描连接池。stdio 空闲会话
    // Drop 杀子进程；活着的 HTTP 会话不收，改发 ping（失败则按握手配置重连，
    // 含 OAuth 刷新）。
    {
        let app_handle = app.clone();
        host::async_runtime::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(60));
            loop {
                ticker.tick().await;
                // 启动竞态加固：AppState 可能尚未 manage（极早期 tick），跳过本轮，60s 后再试。
                let Some(state) = app_handle.try_state::<AppState>() else {
                    continue;
                };
                let idle_timeout = state.mcp_idle_timeout();
                let evicted = state.mcp_reap_idle(idle_timeout).await;
                for (server_id, _) in evicted {
                    let _ = app_handle.emit(
                        "mcp-server-state",
                        serde_json::json!({
                            "serverId": server_id,
                            "state": { "kind": "disconnected" },
                        }),
                    );
                }
                state.mcp_keepalive_http(Some(&app_handle)).await;
            }
        });
    }
}

fn wire_peer_handoff_into_gateway(
    app: &host::AppHandle,
    gateway: &std::sync::Arc<remote_web::RemoteWebGateway>,
) {
    let svc = match peer_handoff::ensure_service(app) {
        Ok(svc) => svc,
        Err(error) => {
            eprintln!("Failed to initialize peer handoff service: {error}");
            return;
        }
    };

    let gw_for_pairing = std::sync::Arc::clone(gateway);
    svc.set_client_pairing_issuer(std::sync::Arc::new(move |_client_label, scopes| {
        let now = chrono::Utc::now();
        let snap = gw_for_pairing.snapshot(now);
        let base = if snap.config.bind_mode == remote_web::types::RemoteWebBindMode::Lan {
            snap.network
                .lan_urls
                .into_iter()
                .next()
                .unwrap_or(snap.network.local_url)
        } else {
            snap.network.local_url
        };
        let scope_vec = (!scopes.is_empty()).then(|| scopes.to_vec());
        let issued = gw_for_pairing
            .kivio_link()
            .auth()
            .issue_pairing_credential(&base, None, scope_vec, now)?;
        Ok(peer_handoff::IssuedClientPairingCredential {
            credential: issued.code,
            expires_at: peer_handoff::format_rfc3339_ms(issued.expires_at),
            pairing_url: Some(issued.pairing_url),
        })
    }));

    gateway.set_peer_router(peer_handoff::peer_v1_root_router(std::sync::Arc::clone(
        &svc,
    )));

    gateway.set_extension_rpc_handler(std::sync::Arc::new(|app, cmd, args| match cmd {
        "kivio_peer_settings" => {
            let app_clone = app.clone();
            let action_val = args
                .get("action")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| args.clone());
            Some(Box::pin(async move {
                let parsed: app_mcp::peers::SettingsAction = serde_json::from_value(action_val)
                    .map_err(|e| format!("invalid kivio_peer_settings action: {e}"))?;
                app_mcp::peers::kivio_peer_settings(app_clone, parsed).await
            }))
        }
        "kivio_peer_client_pairing" => {
            let app_clone = app.clone();
            let input_val = args
                .get("input")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| args.clone());
            Some(Box::pin(async move {
                let parsed: peer_handoff::PeerClientPairingInput =
                    serde_json::from_value(input_val)
                        .map_err(|e| format!("invalid kivio_peer_client_pairing input: {e}"))?;
                let res = peer_handoff::kivio_peer_client_pairing(app_clone, parsed).await?;
                serde_json::to_value(res).map_err(|e| e.to_string())
            }))
        }
        "kivio_peer_thread_relay" => {
            let app_clone = app.clone();
            let action_val = args
                .get("action")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| args.clone());
            Some(Box::pin(async move {
                let parsed: peer_handoff::PeerThreadRelayCommandAction =
                    serde_json::from_value(action_val)
                        .map_err(|e| format!("invalid kivio_peer_thread_relay action: {e}"))?;
                peer_handoff::kivio_peer_thread_relay(app_clone, parsed).await
            }))
        }
        "kivio_peer_handoff" => {
            let app_clone = app.clone();
            let action_val = args
                .get("action")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| args.clone());
            Some(Box::pin(async move {
                let parsed: peer_handoff::PeerHandoffCommandAction =
                    serde_json::from_value(action_val)
                        .map_err(|e| format!("invalid kivio_peer_handoff action: {e}"))?;
                peer_handoff::kivio_peer_handoff(app_clone, parsed).await
            }))
        }
        _ => None,
    }));
}

pub(crate) fn shutdown_host_workers(app_handle: &host::AppHandle) {
    let state = app_handle.state::<AppState>();
    host::async_runtime::block_on(extensions::shutdown());
    // 自动化先于 MCP：运行中的图可能正跑 agent loop（依赖 MCP/供应商）或
    // 命令节点（Child 靠 kill_on_drop 收尸）。先标记取消、限时等收尾，
    // 此时运行时还活着，select! 的取消分支才来得及 drop 掉 Child。
    let cancelled = crate::automation::cancel_all_runs(app_handle);
    if cancelled > 0 {
        // 同上：timeout 必须在 async 块里构造。
        let finished = host::async_runtime::block_on(async {
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                crate::automation::wait_runs_finished(app_handle),
            )
            .await
        });
        if finished.is_err() {
            eprintln!("Automation runs did not finish in time on exit.");
        }
    }
    // 带超时：一个卡在握手里的 server 会占着会话锁不放，没有这层
    // 上限的话退出钩子会永久阻塞在主线程上 —— 表现是「点关闭没反应、
    // 进程不退」，连带其余所有 MCP 子进程全留在系统里。
    //
    // ⚠️ `timeout(..)` **必须在 async 块里构造**，不能当参数传给 block_on。
    // 参数在进入运行时之前就求值了，而 `tokio::time::Sleep` 构造时就要求时间
    // 驱动在场，否则 panic「there is no reactor running」。这条 panic 会让
    // 下面整段退出清理（外部 CLI 会话 / 后台命令进程组 / 插件预览）全部不执行
    // —— 表现是每次退出漏一批孤儿子进程，外加退出码 101。
    let drained = host::async_runtime::block_on(async {
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            state.mcp_disconnect_all(),
        )
        .await
    });
    if drained.is_err() {
        // 超时说明某个会话锁拿不到（多半卡在握手里）。优雅关停这条路已经走不通，
        // 按 pid 杀进程树兜底 —— 否则那句「falling back to process kill」就是空话，
        // stdio 子进程（及它自己拉起的孙子）会留在系统里。
        let killed = state.kill_mcp_children_now();
        eprintln!("MCP disconnect timed out on exit; killed {killed} stdio child process tree(s).");
    }
    // 外部 CLI 会话：必须**同步**等它们关完。只 clear 掉 sender 是不够的
    // —— actor 要等下一次被 poll 才会走 close()，而运行时马上就随进程走了，
    // `kill_on_drop` 也因此不会触发（Child 在那个永不 drop 的帧里）。
    // 结果是每次退出留下一批 CLI 进程，各自还挂着自己拉起的 MCP 子进程。
    // 同上：timeout 必须在 async 块里构造。
    let closed = host::async_runtime::block_on(async {
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            state.external_live_sessions().close_all(),
        )
        .await
    });
    if closed.is_err() {
        eprintln!("External CLI sessions did not close in time on exit.");
    }
    app_handle.state::<app_mcp::KivioServer>().shutdown();
    // 杀掉所有跟踪中的后台 run_command 进程组（跨 turn 存活，只在这里或
    // 显式 kill_background 才清理），删除其 per-job 日志，避免孤儿进程/文件。
    host::async_runtime::block_on(state.lsp.shutdown());
    let killed = state.background_commands_handle().kill_all();
    if killed > 0 {
        eprintln!("Killed {killed} background command process group(s) on exit.");
    }
}
