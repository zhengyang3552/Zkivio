#![cfg_attr(target_os = "macos", allow(unexpected_cfgs))]

mod daemon;
pub mod host;
pub use daemon::run_headless_daemon;

pub mod agents;
pub mod api;
pub mod app_data;
mod app_mcp;
#[doc(hidden)]
pub use app_mcp::stdio::{run_stdio_mcp_bridge, STDIO_MCP_BRIDGE_ARG};
pub mod automation;
pub mod backup;
pub mod bots;
#[cfg(feature = "desktop")]
pub mod capture_geometry;
pub mod chat;
pub mod commands;
mod computer_control;
pub mod connectors;
#[cfg(feature = "desktop")]
pub mod desktop_pet;
pub mod dock;
#[path = "../../extensions/sdk/native.rs"]
mod extension_sdk;
mod extensions;
pub mod external_agents;
pub mod fonts;
mod host_startup;
mod html_preview;
mod html_render;
pub mod im;
pub mod kivio_link;
#[cfg(feature = "desktop")]
pub mod lens;
#[cfg(feature = "desktop")]
pub mod lens_commands;
#[cfg(all(feature = "desktop", any(target_os = "macos", test)))]
mod macos_hang_watchdog;
#[cfg(all(feature = "desktop", target_os = "macos"))]
pub mod macos_ocr;
pub mod market;
pub mod mcp;
pub mod native_tools;
pub mod network_proxy;
pub mod notes;
pub mod offline_models;
mod opencode_free;
pub mod path_env;
pub mod peer_handoff;
#[cfg(feature = "desktop")]
mod plugin_link;
pub mod plugins;
pub mod proc;
pub mod prompts;
pub mod provider_oauth;
pub mod provider_request;
pub mod rapidocr;
#[path = "../../extensions/study/native/mod.rs"]
pub mod reading;
pub mod remote_web;
#[cfg(feature = "desktop")]
pub mod replace_translation;
pub mod scheduled_tasks;
#[cfg(all(feature = "desktop", target_os = "macos"))]
pub mod sck;
#[cfg(feature = "desktop")]
pub mod screenshot;
pub mod self_config;
pub mod settings;
#[cfg(feature = "desktop")]
pub mod shortcuts;
pub mod skills;
pub mod state;
pub mod updates;
pub mod usage;
pub mod utils;
#[cfg(feature = "desktop")]
mod voice_codex;
#[cfg(feature = "desktop")]
mod voice_live;
pub mod web_search;
#[cfg(all(feature = "desktop", any(test, target_os = "macos")))]
pub(crate) mod window_focus;
#[cfg(feature = "desktop")]
pub mod windows;
#[cfg(all(feature = "desktop", target_os = "windows"))]
pub mod windows_ocr;

#[cfg(feature = "desktop")]
use std::time::Duration;

#[cfg(feature = "desktop")]
use plugin_link::PluginLink;
#[cfg(feature = "desktop")]
use tauri::Manager;
#[cfg(feature = "desktop")]
use tauri::State;
#[cfg(all(feature = "desktop", target_os = "macos"))]
use tauri_plugin_autostart::MacosLauncher;
#[cfg(feature = "desktop")]
use tauri_plugin_single_instance::init as init_single_instance;

#[cfg(feature = "desktop")]
use commands::initialize_launch_at_startup;
#[cfg(feature = "desktop")]
use native_tools::cleanup_stale_sandbox_exports;
#[cfg(feature = "desktop")]
use screenshot::cleanup_orphan_temp_files;
#[cfg(all(feature = "desktop", target_os = "macos"))]
use shortcuts::set_macos_regular_activation_policy;
#[cfg(feature = "desktop")]
use shortcuts::{
    display_hotkey_errors, hide_chat_window, open_chat_window, open_settings_window_for_activation,
    register_hotkeys, setup_tray,
};
#[cfg(feature = "desktop")]
use state::AppState;
#[cfg(feature = "desktop")]
use updates::check_github_latest_release;
#[cfg(all(feature = "desktop", target_os = "macos"))]
use windows::{ensure_overlay_panel, restore_previous_frontmost_app};

/// 自启动参数，用于区分用户手动启动和系统自动启动
#[cfg(feature = "desktop")]
const AUTOSTART_ARG: &str = "--from-autostart";

#[cfg(all(feature = "desktop", target_os = "macos"))]
const USER_WINDOW_LABELS: &[&str] = &["chat", "translator"];

#[cfg(all(feature = "desktop", target_os = "macos"))]
fn first_visible_user_window(app: &tauri::AppHandle) -> Option<tauri::WebviewWindow> {
    USER_WINDOW_LABELS
        .iter()
        .find_map(|label| {
            app.get_webview_window(label)
                .filter(|window| window.is_visible().ok().unwrap_or(false))
        })
        .or_else(|| crate::chat::popout::first_visible_popout(app))
}

/// Windows：让本进程退出 EcoQoS 执行速度节流，使其在无窗口/后台空闲时仍保持正常调度，
/// 避免全局热键的 WM_HOTKEY 消息泵被饿死。ControlMask=EXECUTION_SPEED + StateMask=0 表示
/// "由本进程接管该项节流并关闭它"。best-effort：失败静默忽略。
#[cfg(all(feature = "desktop", target_os = "windows"))]
fn disable_process_power_throttling() {
    use ::windows::Win32::System::Threading::{
        GetCurrentProcess, ProcessPowerThrottling, SetProcessInformation,
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_STATE,
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    unsafe {
        let _ = SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &state as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

// Generate once: on macOS this macro embeds a process-wide Info.plist symbol.
// The identity regression test must use the same context as the application.
#[cfg(feature = "desktop")]
fn app_context() -> tauri::Context<tauri::Wry> {
    tauri::generate_context!()
}

#[cfg(feature = "desktop")]
use host::lifecycle::{
    ensure_async_runtime, install_host_services, install_host_work, install_runtime,
    load_runtime_settings, shutdown_host_workers, start_host_workers,
};

/// 应用入口函数
/// 初始化 Tauri Builder，加载插件，配置窗口事件处理，设置全局状态、热键和托盘
#[cfg(feature = "desktop")]
pub fn run() {
    tauri::async_runtime::set(ensure_async_runtime().handle().clone());
    let context = app_context();
    assert_eq!(
        context.config().identifier,
        app_data::APP_IDENTIFIER,
        "Tauri and headless storage identities must match"
    );

    assert!(
        !cfg!(debug_assertions) || app_data::is_dev(),
        "Debug GUI builds must use the Dev identity: run npm run dev or pass --config src-tauri/tauri.dev.conf.json"
    );

    // GUI launches don't always inherit the *current* user PATH, so packaged
    // builds can't find user-installed CLIs. Enrich the process PATH once,
    // before any window creation or CLI probing. macOS: login-shell PATH is not
    // inherited from Finder/Dock. Windows: explorer's PATH is a stale login-time
    // snapshot, so read the current value from the registry, then also run the
    // user's PowerShell profile to pick up version-manager dirs (fnm/nvm) that
    // never touch the registry. No-op on Linux. Locale is the other half of
    // the same gap (see ensure_utf8_locale below). See `path_env` module docs.
    #[cfg(target_os = "macos")]
    path_env::enrich_path_macos();
    #[cfg(target_os = "windows")]
    path_env::enrich_path_windows();
    // Same GUI-launch gap as PATH: Finder/Dock often hands us no LANG, so libc
    // stays in C and BSD `ls` prints `?` for CJK filenames. One process-wide
    // fix is inherited by the dock PTY, run_command, MCP, and CLI probes.
    path_env::ensure_utf8_locale();

    let autostart_plugin = {
        #[cfg(target_os = "macos")]
        {
            tauri_plugin_autostart::Builder::new()
                .arg(AUTOSTART_ARG)
                .macos_launcher(MacosLauncher::LaunchAgent)
                .build()
        }
        #[cfg(not(target_os = "macos"))]
        {
            tauri_plugin_autostart::Builder::new()
                .arg(AUTOSTART_ARG)
                .build()
        }
    };

    // Installers register plugins.deep-link.desktop. Windows/Linux deliver an
    // argv URL, while macOS can deliver Opened even before setup. Keep only the
    // latest destination until the desktop is ready to create the chat window.
    let (plugin_links, mut plugin_link_rx) =
        tokio::sync::watch::channel(PluginLink::from_args(&std::env::args().collect::<Vec<_>>()));
    let instance_links = plugin_links.clone();

    tauri::Builder::default()
        .register_asynchronous_uri_scheme_protocol("kivio-preview", |context, request, responder| {
            let app = host::AppHandle::from(context.app_handle().clone());
            tauri::async_runtime::spawn_blocking(move || {
                responder.respond(html_preview::serve(&app, request));
            });
        })
        .plugin(init_single_instance(move |app, args, _cwd| {
            if let Some(link) = PluginLink::from_args(&args) {
                instance_links.send_replace(Some(link));
            } else if let Err(err) = open_settings_window_for_activation(app) {
                eprintln!("Single-instance activation failed: {err}");
            }
        }))
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_store::Builder::default().build())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(autostart_plugin)
        .on_page_load(|webview, payload| {
            if webview.label() == "chat" && payload.event() == tauri::webview::PageLoadEvent::Started {
                if let Some(voice) = webview.app_handle().try_state::<voice_codex::VoiceCodexService>() {
                    voice.cancel();
                }
            }
        })
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::CloseRequested { api, .. } => {
                if window.label() == "chat" {
                    let keep_alive = window
                        .app_handle()
                        .state::<AppState>()
                        .settings_read()
                        .keep_chat_window_alive
                        || window
                            .app_handle()
                            .try_state::<std::sync::Arc<remote_web::RemoteWebGateway>>()
                            .is_some_and(|gateway| gateway.is_running());
                    if keep_alive {
                        api.prevent_close();
                        chat::notification_viewing::clear_window(window.label());
                        hide_chat_window(window.app_handle(), window);
                    }
                    return;
                }
                if crate::chat::popout::is_popout_label(window.label()) {
                    // 弹出窗关即销毁，不走主聊天窗 keep-alive。
                    return;
                }
                if window.label() == "lens" || window.label() == "translate" {
                    api.prevent_close();
                    // Windows：原生关闭（Alt+F4 等 WM_CLOSE）也要走完整清理 + destroy，回收内存，
                    // 不留隐藏僵尸 overlay（active_overlay_window 只认可见窗，hide 掉的再也销毁不到）。
                    #[cfg(target_os = "windows")]
                    {
                        let _ = lens_commands::lens_close(window.app_handle().clone());
                    }
                    // macOS：换回原类后可安全 destroy（见 windows::destroy_overlay_window），
                    // 原生关闭也走完整清理 + destroy 回收内存，不留隐藏僵尸 overlay。
                    #[cfg(not(target_os = "windows"))]
                    {
                        let _ = lens_commands::lens_close(window.app_handle().clone());
                    }
                    return;
                }
                // 翻译浮层若仍收到默认 CloseRequested，必须拦截并走安全销毁：先恢复
                // TaoWindow 原类，再 destroy WebView/NSPanel，同时把前台交还给打开它之前的 App。
                #[cfg(target_os = "macos")]
                if window.label() == windows::TRANSLATOR_WINDOW_LABEL {
                    api.prevent_close();
                    let handle = window.app_handle();
                    let st = handle.state::<AppState>();
                    restore_previous_frontmost_app(handle, st.frontmost_apps().translator());
                    if let Some(webview_window) = handle.get_webview_window(windows::TRANSLATOR_WINDOW_LABEL) {
                        windows::destroy_overlay_window(&webview_window);
                    }
                    return;
                }
            }
            tauri::WindowEvent::Focused(false) => {
                chat::notification_viewing::clear_window(window.label());
            }
            tauri::WindowEvent::Focused(true) =>
            {
                #[cfg(target_os = "macos")]
                if window.label() == "lens" || window.label() == "translate" {
                    if let Some(webview_window) =
                        window.app_handle().get_webview_window(window.label())
                    {
                        ensure_overlay_panel(&webview_window);
                    }
                }
            }
            tauri::WindowEvent::Destroyed => {
                let label = window.label();
                if let Some(flows) = window.app_handle().try_state::<connectors::OAuthFlows>() {
                    flows.cancel_window(label);
                }
                chat::notification_viewing::clear_window(label);
                if crate::chat::popout::is_popout_label(label) {
                    crate::chat::popout::on_popout_destroyed(window.app_handle(), label);
                } else if label == "chat" {
                    window.app_handle().state::<voice_codex::VoiceCodexService>().cancel();
                    crate::chat::protocol::unsubscribe_label(
                        &window.app_handle().state::<AppState>(),
                        "chat",
                    );
                }
                #[cfg(target_os = "macos")]
                if label == "chat" || crate::chat::popout::is_popout_label(label) {
                    crate::chat::popout::sync_macos_activation_policy(window.app_handle());
                }
            }
            _ => {}
        })
        .setup(move |app| {
            let host = host::AppHandle::from(app.handle().clone());
            let app_data_dir = app.path().app_data_dir()?;
            let (desktop_ownership_guard, reused_daemon_bootstrap) =
                match kivio_link::ownership::ServerOwnershipGuard::acquire(&app_data_dir) {
                    Ok(guard) => (Some(guard), None),
                    Err(kivio_link::ownership::OwnershipError::AlreadyOwned { .. }) => {
                        match tauri::async_runtime::block_on(
                            kivio_link::ownership::probe_reusable_local_daemon(&app_data_dir),
                        ) {
                            Some(reused) => (None, Some(reused)),
                            None => {
                                return Err(std::io::Error::other(format!(
                                    "A Kivio server already owns {}. Stop that server before launching another owner.",
                                    app_data_dir.display()
                                ))
                                .into());
                            }
                        }
                    }
                    Err(err) => return Err(std::io::Error::other(err.to_string()).into()),
                };
            let reusing_local_daemon = reused_daemon_bootstrap.is_some();

            host_startup::recover_data(&app_data_dir, desktop_ownership_guard.as_ref())?;
            if !reusing_local_daemon {
                provider_oauth::enable_desktop_legacy_migration(app.handle());
                extensions::resume(host.clone());
            }
            let launched_from_autostart = std::env::args().any(|arg| arg == AUTOSTART_ARG);

            // Windows：退出后台执行速度节流（EcoQoS）。无可见窗口时进程会被 Win11 当后台空闲
            // 进程节流,饿死全局热键的 WM_HOTKEY 消息泵 → 热键失灵（托盘点击是 shell 唤醒故仍
            // 可用）。退出 EXECUTION_SPEED 节流后,即便无窗口空闲也保持正常调度,热键消息泵持续工作。
            #[cfg(target_os = "windows")]
            disable_process_power_throttling();

            #[cfg(target_os = "macos")]
            {
                if launched_from_autostart {
                    let _ = app
                        .handle()
                        .set_activation_policy(tauri::ActivationPolicy::Accessory);
                } else {
                    set_macos_regular_activation_policy(app.handle());
                }
            }

            if !reusing_local_daemon {
                if !app_data::is_dev() {
                    cleanup_orphan_temp_files();
                    cleanup_stale_sandbox_exports();
                }
                chat::gc::sweep_conversation_side_artifacts(&host);
            }

            let mut settings = load_runtime_settings(&host, desktop_ownership_guard.as_ref())?;
            if !reusing_local_daemon {
                if let Err(err) = initialize_launch_at_startup(&host, &mut settings) {
                    eprintln!("Failed to initialize launch-at-startup setting: {err}");
                }
            }
            // 开机自启带 `--from-autostart` 时不弹窗；用户显式打开「启动后最小化到托盘」时
            // 任何启动路径都不弹（含参数丢失的自启、开始菜单快捷方式）。
            app.manage(chat::popout::PopoutCreation::default());
            let skip_chat_on_launch =
                launched_from_autostart || settings.launch_minimized_to_tray;
            #[cfg(target_os = "macos")]
            if skip_chat_on_launch {
                let _ = app
                    .handle()
                    .set_activation_policy(tauri::ActivationPolicy::Accessory);
            }
            let usage_dir = usage::usage_dir(&host).unwrap_or_else(|err| {
                eprintln!("Failed to initialize usage ledger dir: {err}");
                std::env::temp_dir().join("kivio-usage")
            });

            install_runtime(&host, settings, usage_dir);
            app.manage(voice_codex::VoiceCodexService::default());
            install_host_work(&host, &app_data_dir, desktop_ownership_guard.as_ref())?;
            if let Some(guard) = desktop_ownership_guard {
                install_host_services(&host, &app_data_dir, guard, "desktop")?;
            } else if let Some(client) = reused_daemon_bootstrap {
                // Client state only. Opening a second gateway also opens the owner's
                // shell database and reaps its relay worker ledger.
                app.manage(client);
                app.manage(chat::draft_journal::RecoveryFailures::default());
            }

            if let Err(err) = register_hotkeys(&app.handle()) {
                eprintln!(
                    "Failed to register hotkeys: {}",
                    display_hotkey_errors(&err)
                );
            }
            if let Err(err) = desktop_pet::initialize(&app.handle()) {
                eprintln!("Failed to initialize desktop pet: {err}");
            }
            if !reusing_local_daemon {
                start_host_workers(&host);
                crate::remote_web::install(&host);
            }
            if let Err(err) = setup_tray(&app.handle()) {
                eprintln!("Failed to setup tray: {err}");
            }

            // 启动后 5s 静默检查更新（settings.auto_check_update 控制）
            // 发现新版 → emit "update-available" 事件，前端 Settings 打开时会展示提示
            // 失败 / 限流 / 网络问题全部静默，不打扰用户
            let app_handle = host.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_secs(5)).await;
                // 启动竞态加固：若 AppState 尚未 manage（异常早期），直接跳过本次更新检查。
                let Some(state) = host::Manager::try_state::<AppState>(&app_handle) else {
                    return;
                };
                if !state.settings_read().auto_check_update {
                    return;
                }
                if let Ok(value) = check_github_latest_release(state).await {
                    if value
                        .get("available")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                    {
                        let _ = host::Emitter::emit(&app_handle, "update-available", value);
                    }
                }
            });

            // 无头测试通道（probe）——仅 debug 构建。轮询 <app_data>/chat_probe/request.json，
            // 走与聊天窗口相同的生成路径并把结果写 result.json，供自动化真实验证工具调用。
            #[cfg(debug_assertions)]
            if !reusing_local_daemon {
                let app_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    crate::chat::probe::run_probe_watcher(app_handle.into()).await;
                });
            }

            // MCP connects when generation discovers tools or the user explicitly
            // enables/tests a server. Tray startup must not launch tool processes.

            // An explicit plugin link supersedes launch-to-tray. Keep the
            // normal delayed opener from resetting the plugin page to chat.
            let app_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let mut initial = true;
                loop {
                    let link = plugin_link_rx.borrow_and_update().clone();
                    let opened = match link {
                        Some(link) => shortcuts::open_plugin_details(&app_handle, &link),
                        None if initial && !skip_chat_on_launch => open_chat_window(&app_handle),
                        None => Ok(()),
                    };
                    if let Err(err) = opened {
                        eprintln!("Failed to open desktop window: {err}");
                    }
                    initial = false;
                    if plugin_link_rx.changed().await.is_err() {
                        break;
                    }
                }
            });
            #[cfg(target_os = "macos")]
            macos_hang_watchdog::start(app.handle());
            Ok(())
        })
        .invoke_handler(|invoke| {
            if extensions::owns_command(invoke.message.command()) {
                return extensions::invoke(invoke);
            }
            let handler: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = tauri::generate_handler![
            extensions::extensions_list,
            extensions::extensions_set_enabled,
            html_preview::create_html_preview,
            html_preview::release_html_preview,
            desktop_pet::desktop_pet_get_enabled,
            desktop_pet::desktop_pet_set_enabled,
            provider_oauth::provider_oauth_start,
            provider_oauth::provider_oauth_poll,
            provider_oauth::provider_oauth_cancel,
            provider_oauth::chatgpt::provider_oauth_chatgpt_accounts,
            provider_oauth::provider_oauth_disconnect,
            provider_oauth::usage::provider_oauth_usage,
            provider_oauth::account::provider_oauth_account,
            chat::media_station::media_station_list,
            chat::media_station::media_station_start,
            chat::media_station::media_station_cancel,
            chat::media_station::media_station_delete,
            chat::media_station::media_station_resume,
            chat::media_station::media_station_read,
            chat::media_station::media_station_export,
            chat::media_station::media_station_reference,
            voice_live::voice_live_start,
            voice_live::voice_delegate,
            voice_codex::voice_codex_reserve,
            voice_codex::voice_codex_start,
            voice_codex::voice_codex_stop,
            voice_codex::voice_codex_mute,
            commands::get_settings,
            windows::chat_window_apply_mica,
            windows::chat_window_set_material_appearance,
            windows::chat_window_set_opaque,
            windows::chat_traffic_light_center_y,
            chat::notification_viewing::chat_report_notification_view,
            windows::chat_remember_last_route,
            fonts::list_system_fonts,
            commands::get_default_prompt_templates,
            commands::save_settings,
            commands::set_favorite_models,
            commands::mark_release_highlights_seen,
            commands::set_translate_card_size,
            backup::webdav::webdav_load,
            backup::webdav::webdav_save,
            backup::webdav::webdav_test,
            network_proxy::network_proxy_test,
            backup::webdav::webdav_list,
            backup::webdav::webdav_upload,
            backup::webdav::webdav_download,
            backup::webdav::webdav_release,
            backup::webdav::webdav_delete,
            commands::export_settings,
            backup::export_chat_backup,
            backup::restore_chat_backup,
            commands::import_settings,
            commands::open_settings_window,
            commands::close_translator_window,
            commands::resolve_translation_target_lang,
            commands::translate_text,
            commands::commit_translation,
            commands::open_external,
            commands::open_local_file,
            commands::reveal_local_file,
            commands::open_data_url_file,
            commands::open_html_preview,
            html_preview::open_html_render,
            lens_commands::explain_read_image,
            lens_commands::lens_read_freeze_frame,
            lens_commands::lens_read_image,
            commands::fetch_models,
            commands::test_provider_connection,
            commands::test_web_search,
            commands::get_permission_status,
            commands::open_permission_settings,
            lens_commands::lens_list_windows,
            lens_commands::lens_capture_window,
            lens_commands::lens_capture_region,
            lens_commands::lens_register_annotated_image,
            lens_commands::lens_copy_image_to_clipboard,
            lens_commands::lens_save_annotated_png,
            lens_commands::lens_ask,
            lens_commands::lens_send_to_chat,
            lens_commands::lens_send_history_to_chat,
            lens_commands::lens_translate,
            lens_commands::lens_translate_text,
            lens_commands::lens_replace_translate,
            lens_commands::lens_cancel_stream,
            lens_commands::lens_focus_webview,
            lens_commands::lens_close,
            lens_commands::lens_set_escape_guard,
            lens_commands::lens_take_reset_payload,
            lens_commands::lens_set_floating,
            lens_commands::lens_animate_floating,
            commands::take_lens_selection,
            lens_commands::lens_commit_image_to_history,
            lens_commands::lens_delete_history_image,
            updates::check_github_latest_release,
            chat::model_database::get_model_database,
            chat::model_database::update_model_database,
            updates::download_update_asset,
            updates::install_update_and_quit,
            commands::rapidocr_status,
            commands::rapidocr_install,
            commands::replace_translation_pack_status,
            commands::replace_translation_pack_install,
            usage::usage_get_stats,
            usage::usage_clear,
            usage::usage_sync_cli,
            chat::commands::interaction::get_request_debug_records,
            chat::commands::interaction::clear_request_debug_records,
            chat::protocol::chat_sync_state,
            chat::protocol::chat_protocol_subscribe,
            chat::popout::chat_open_conversation_popout,
            chat::popout::chat_focus_conversation_popout,
            chat::popout::chat_close_conversation_popout,
            chat::popout::chat_list_conversation_popouts,
            // Chat 模块命令
            chat::commands::catalog::chat_get_conversations,
            chat::commands::catalog::chat_get_conversation_summaries,
            app_mcp::peers::kivio_peer_settings,
            peer_handoff::kivio_peer_client_pairing,
            peer_handoff::kivio_peer_thread_relay,
            peer_handoff::kivio_peer_handoff,
            chat::commands::interaction::chat_list_background_tasks,
            chat::commands::interaction::chat_clear_finished_background_tasks,
            chat::commands::interaction::chat_stop_external_background_task,
            chat::commands::interaction::chat_kill_background_command,
            chat::commands::catalog::chat_search_conversations,
            chat::commands::catalog::chat_query_conversations,
            chat::commands::catalog::chat_get_conversation,
            chat::orchestration::chat_get_delegated_task,
            chat::orchestration::chat_get_delegation_projection,
            chat::orchestration::chat_get_pending_delegation_parents,
            chat::orchestration::chat_cancel_delegated_task,
            chat::commands::catalog::chat_get_conversation_window,
            chat::commands::catalog::chat_get_conversation_directory,
            chat::commands::catalog::chat_get_conversation_page,
            chat::commands::history_tool_results::chat_get_tool_result,
            chat::turn_diff::chat_get_turn_diff,
            chat::export::chat_export_conversation_markdown,
            chat::export::chat_export_set_backup,
            chat::export::chat_import_set_backup,
            chat::commands::catalog::chat_create_conversation,
            chat::commands::catalog::chat_import_external_conversation,
            chat::commands::catalog::chat_create_builder_conversation,
            chat::commands::catalog::chat_get_assistants,
            chat::commands::catalog::chat_create_assistant,
            chat::commands::catalog::chat_update_assistant,
            chat::commands::catalog::chat_duplicate_assistant,
            chat::commands::catalog::chat_delete_assistant,
            chat::commands::catalog::device_pending_interactions,
            chat::commands::catalog::device_project_identities,
            chat::commands::catalog::chat_get_projects,
            chat::commands::catalog::chat_reorder_projects,
            chat::commands::catalog::chat_get_conversation_pins,
            chat::commands::catalog::chat_set_conversation_pins,
            chat::commands::catalog::chat_create_project,
            chat::commands::catalog::chat_clone_project,
            chat::commands::catalog::chat_update_project,
            chat::commands::catalog::chat_delete_project,
            chat::commands::catalog::chat_project_open_folder,
            chat::commands::catalog::chat_get_sets,
            chat::commands::catalog::chat_reorder_sets,
            chat::commands::catalog::chat_create_set,
            chat::commands::catalog::chat_update_set,
            chat::commands::catalog::chat_delete_set,
            chat::commands::context::chat_get_context_stats,
            chat::commands::context::chat_compress_context,
            chat::commands::context::chat_clear_context,
            chat::commands::interaction::chat_take_external_sends,
            chat::commands::interaction::chat_ack_external_send,
            chat::commands::interaction::chat_renew_external_sends,
            chat::commands::interaction::chat_release_external_sends,
            chat::commands::interaction::chat_set_agent_plan_mode,
            chat::commands::interaction::chat_execute_agent_plan,
            chat::goal::chat_get_goal,
            chat::goal::chat_start_goal,
            chat::goal::chat_edit_goal,
            chat::goal::chat_pause_goal,
            chat::goal::chat_resume_goal,
            chat::goal::chat_cancel_goal,
            chat::goal::chat_set_goal_user_queue_pending,
            chat::commands::send::chat_continue_goal,
            chat::commands::send::chat_send_message,
            chat::commands::interaction::chat_cancel_stream,
            chat::sub_agent::commands::chat_subagent_snapshot,
            chat::sub_agent::commands::chat_subagent_waiting,
            chat::sub_agent::commands::chat_subagent_roles,
            chat::sub_agent::commands::chat_subagent_open,
            chat::sub_agent::commands::chat_subagent_send,
            chat::sub_agent::commands::chat_subagent_kill,
            chat::sub_agent::commands::chat_subagent_park,
            chat::sub_agent::commands::chat_subagent_transcript,
            chat::sub_agent::commands::chat_subagent_activity,
            chat::commands::interaction::chat_confirm_tool_call,
            chat::commands::interaction::chat_respond_session_consent,
            chat::commands::interaction::chat_submit_user_choice,
            chat::commands::interaction::chat_steer_message,
            chat::commands::interaction::chat_follow_up_message,
            chat::commands::attachments::chat_read_attachment,
            chat::artifacts::chat_artifacts_list,
            chat::artifacts::chat_artifact_action,
            chat::commands::attachments::chat_open_attachment,
            chat::commands::attachments::chat_reveal_attachment,
            chat::commands::attachments::chat_open_generated_artifact,
            chat::commands::attachments::chat_reveal_generated_artifact,
            chat::commands::attachments::chat_save_pasted_image,
            chat::commands::attachments::chat_save_pasted_attachment,
            chat::commands::attachments::chat_inspect_attachment_paths,
            chat::commands::attachments::chat_read_clipboard_files,
            chat::commands::attachments::chat_read_clipboard,
            chat::commands::attachments::chat_write_clipboard_text,
            chat::commands::mutations::chat_delete_conversation,
            chat::commands::mutations::chat_update_conversation,
            chat::commands::title::chat_regenerate_title,
            chat::commands::worktree::chat_create_conversation_worktree,
            chat::commands::worktree::chat_generate_commit_message,
            chat::workspace_board::workspace_board_snapshot,
            chat::workspace_board::workspace_board_project_git,
            chat::workspace_board::workspace_board_update_config,
            chat::workspace_board::workspace_board_update_items,
            chat::workspace_board::workspace_board_create_workspace,
            chat::commands::prompt_optimize::chat_optimize_prompt,
            chat::commands::side_ask::chat_side_ask_stream,
            chat::commands::side_ask::chat_side_ask_cancel,
            chat::commands::mutations::chat_bulk_update_conversations,
            chat::commands::mutations::chat_bulk_delete_conversations,
            chat::commands::reasoning::chat_thinking_capabilities_for_model,
            chat::commands::mutations::chat_update_message,
            chat::commands::mutations::chat_delete_message,
            chat::commands::mutations::chat_set_group_selection,
            chat::commands::mutations::chat_get_branches,
            chat::commands::mutations::chat_switch_branch,
            chat::commands::mutations::chat_reply_with_model,
            chat::commands::mutations::chat_regenerate_message,
            chat::commands::mutations::chat_rewind_to_message,
            chat::commands::mutations::chat_fork_conversation,
            external_agents::commands::chat_detect_external_agents,
            external_agents::commands::chat_detect_external_agent_models,
            external_agents::commands::chat_external_cli_account,
            external_agents::commands::chat_external_cli_redeem_codex_reset_credit,
            external_agents::commands::chat_list_external_cli_slash_commands,
            external_agents::composer_plugins::chat_list_composer_plugins,
            external_agents::commands::chat_external_cli_pi_agent_dir,
            external_agents::commands::chat_external_cli_scan_cc_switch,
            external_agents::commands::chat_external_cli_import_cc_switch,
            external_agents::commands::chat_external_cli_fetch_relay_models,
            external_agents::installer::chat_external_cli_install_info,
            external_agents::installer::chat_external_cli_install,
            external_agents::installer::chat_external_cli_cancel_install_wait,
            external_agents::installer::chat_external_cli_open_config_dir,
            external_agents::pi_extensions::chat_pi_extensions_inventory,
            external_agents::pi_extensions::chat_pi_extension_set_enabled,
            external_agents::pi_extensions::chat_pi_extension_install,
            external_agents::pi_extensions::chat_pi_extension_update,
            external_agents::pi_extensions::chat_pi_extension_remove,
            external_agents::pi_extensions::chat_pi_extension_open,
            external_agents::pi_extensions::chat_pi_extensions_open_dir,
            external_agents::pi_skills::chat_pi_skills_inventory,
            external_agents::pi_skills::chat_pi_skill_set_enabled,
            external_agents::pi_skills::chat_pi_skill_commands_set_enabled,
            external_agents::pi_skills::chat_pi_skill_add_path,
            external_agents::pi_skills::chat_pi_skill_remove_path,
            external_agents::pi_skills::chat_pi_skill_remove,
            external_agents::pi_skills::chat_pi_skill_open,
            external_agents::pi_skills::chat_pi_skills_open_dir,
            external_agents::dsh_plugins::chat_dsh_plugin_settings_get,
            external_agents::dsh_plugins::chat_dsh_plugin_settings_save,
            external_agents::dsh_plugins::chat_dsh_plugin_inventory,
            external_agents::dsh_plugins::chat_dsh_open_settings_file,
            external_agents::dsh_plugins::chat_dsh_official_credential_status,
            external_agents::dsh_plugins::chat_dsh_official_credential_save,
            external_agents::dsh_plugins::chat_dsh_native_provider_get,
            external_agents::dsh_plugins::chat_dsh_native_provider_delete,
            external_agents::dsh_profile::chat_dsh_list_agent_presets,
            external_agents::commands::chat_set_agent_runtime,
            external_agents::commands::chat_list_importable_cli_sessions,
            external_agents::commands::chat_import_cli_sessions,
            external_agents::commands::chat_imported_history_stale,
            external_agents::commands::chat_external_native_session_id,
            chat::memory::chat_memory_get,
            chat::memory::chat_memory_save,
            chat::memory::chat_memory_open_folder,
            mcp::registry::chat_mcp_list_tools,
            mcp::registry::chat_mcp_test_server,
            computer_control::computer_control_check,
            computer_control::computer_control_status,
            computer_control::computer_control_install,
            computer_control::computer_control_update,
            mcp::registry::chat_mcp_import_json,
            mcp::registry::chat_cli_import_scan,
            mcp::registry::chat_mcp_server_status,
            mcp::registry::chat_mcp_list_tool_defs,
            mcp::registry::chat_mcp_reload_server,
            mcp::registry::chat_mcp_warmup,
            mcp::registry::mcp_app_load_resource,
            mcp::registry::mcp_app_call_tool,
            connectors::connector_oauth_connect,
            connectors::connector_oauth_cancel,
            market::market_snapshot,
            market::market_refresh,
            market::market_install,
            market::market_uninstall,
            market::market_set_enabled,
            plugins::plugins_list,
            plugins::packages::plugin_packages_list,
            plugins::packages::details::plugin_packages_describe,
            plugins::marketplaces::plugin_marketplaces_describe,
            plugins::marketplaces::plugin_marketplaces_list,
            plugins::marketplaces::plugin_marketplaces_add,
            plugins::marketplaces::plugin_marketplaces_refresh,
            plugins::marketplaces::plugin_marketplaces_remove,
            plugins::marketplaces::plugin_marketplaces_install,
            plugins::packages::plugin_packages_import,
            plugins::packages::plugin_packages_set_enabled,
            plugins::packages::plugin_packages_remove,
            plugins::packages::workflow_hooks_get,
            plugins::packages::workflow_hooks_save,
            plugins::plugins_list_cached,
            plugins::plugins_install_brief,
            plugins::plugins_run_official_install,
            plugins::plugins_set_enabled,
            plugins::plugins_uninstall,
            notes::notes_list,
            notes::notes_search,
            notes::notes_read,
            notes::notes_create,
            notes::notes_update,
            notes::notes_delete,
            notes::notes_trash_list,
            notes::notes_restore,
            notes::notes_folders_list,
            notes::notes_folder_create,
            notes::notes_folder_rename,
            notes::notes_folder_delete,
            notes::notes_open_folder,
            notes::notes_dir_path,
            automation::commands::automation_list,
            automation::commands::automation_get,
            automation::commands::automation_save,
            automation::commands::automation_delete,
            automation::commands::automation_set_enabled,
            automation::commands::automation_run,
            automation::commands::automation_test_node,
            automation::commands::automation_validate,
            automation::commands::automation_cancel,
            automation::commands::automation_active_run,
            automation::commands::chat_workflow_runs,
            automation::commands::automation_export,
            automation::commands::automation_import,
            automation::commands::automation_runs_list,
            automation::commands::automation_run_get,
            scheduled_tasks::commands::scheduled_tasks_snapshot,
            scheduled_tasks::commands::scheduled_task_save,
            scheduled_tasks::commands::scheduled_task_delete,
            scheduled_tasks::commands::scheduled_task_set_enabled,
            scheduled_tasks::commands::scheduled_task_run_now,
            scheduled_tasks::commands::scheduled_task_runs,
            scheduled_tasks::commands::scheduled_task_preview,
            scheduled_tasks::commands::scheduled_task_run_delete,
            scheduled_tasks::commands::scheduled_task_cancel_run,
            scheduled_tasks::commands::scheduled_tasks_runs_dashboard,
            scheduled_tasks::commands::scheduled_task_webhook_status,
            scheduled_tasks::commands::scheduled_task_webhook_issue,
            scheduled_tasks::commands::scheduled_task_webhook_revoke,
            chat::commands::catalog::chat_session_skills,
            skills::chat_skills_list,
            skills::chat_skills_read,
            skills::chat_skills_import,
            skills::chat_skills_uninstall,
            skills::chat_skills_install_from_url,
            skills::chat_skills_open_folder,
            chat::knowledge_base::commands::kb_list_libraries,
            chat::knowledge_base::commands::kb_create_library,
            chat::knowledge_base::commands::kb_rename_library,
            chat::knowledge_base::commands::kb_delete_library,
            chat::knowledge_base::commands::kb_list_documents,
            chat::knowledge_base::commands::kb_open_source,
            chat::knowledge_base::commands::kb_delete_document,
            chat::knowledge_base::commands::kb_retrieval_test,
            chat::knowledge_base::ingest::kb_upload_document,
            chat::knowledge_base::ingest::kb_import_url,
            chat::knowledge_base::ingest::kb_reindex_library,
            chat::knowledge_base::ingest::kb_update_embedding,
            chat::knowledge_base::ingest::kb_set_embed_batch_size,
            // Dock 模块命令（右侧文件树 + Git 面板 + 终端面板 + workspace 监听）
            dock::dock_resolve_cwd,
            dock::fs::dock_fs_list,
            dock::fs::dock_fs_search,
            dock::fs::dock_fs_read,
            dock::fs::dock_project_icon,
            dock::fs::dock_fs_write,
            dock::fs::dock_fs_create,
            dock::fs::dock_fs_rename,
            dock::fs::dock_fs_move,
            dock::fs::dock_fs_delete,
            dock::fs::dock_fs_open_path,
            dock::fs::dock_open_in_editor,
            dock::fs::dock_available_editors,
            dock::git::dock_git_status,
            dock::git::dock_project_repositories,
            dock::git::dock_git_snapshot,
            dock::git::dock_git_diff,
            dock::git::dock_git_log,
            dock::git::dock_git_commit_diff,
            dock::git::dock_git_branches,
            dock::git::dock_git_stage,
            dock::git::dock_git_stage_all,
            dock::git::dock_git_unstage,
            dock::git::dock_git_unstage_all,
            dock::git::dock_git_discard,
            dock::git::dock_git_discard_all,
            dock::git::dock_git_commit,
            dock::git::dock_git_push,
            dock::git::dock_git_pull,
            dock::git::dock_git_publish,
            dock::git::dock_git_publish_readiness,
            dock::git::dock_git_switch_branch,
            dock::git::dock_git_create_branch,
            dock::git::dock_git_init,
            dock::git::dock_git_diff_stat,
            dock::git::dock_git_add_to_gitignore,
            dock::pull_requests::dock_pr_list,
            dock::pull_requests::dock_pr_links,
            app_mcp::developer::dock_pr_watch,
            html_render::live::dock_project_preview,
            dock::pull_requests::dock_pr_detail,
            dock::pull_requests::dock_pr_checkout,
            dock::pull_requests::dock_pr_create,
            app_mcp::device::dock_device_control,
            html_render::live::dock_preview_control,
            dock::watch::dock_workspace_watch_set,
            dock::terminal::dock_terminal_create,
            dock::terminal::dock_terminal_read,
            dock::terminal::dock_terminal_write,
            dock::terminal::dock_terminal_resize,
            dock::terminal::dock_terminal_close,
            bots::commands::bots_get_snapshot,
            bots::commands::bots_transfer_return,
            bots::commands::bots_transfer_host,
            chat::inbox::device_notifications,
            chat::inbox::device_notifications_read,
            automation::notify::show_device_notification,
            bots::commands::bots_get_usage,
            bots::commands::bots_list_pages,
            bots::commands::bots_open_page_preview,
            bots::commands::bots_open_page_in_browser,
            bots::commands::bots_delete_page,
            bots::commands::bots_vault_list,
            bots::commands::bots_vault_upsert,
            bots::commands::bots_vault_delete,
            bots::commands::bots_get_peer_request,
            bots::commands::bot_dm_contacts,
            bots::commands::bot_dm_receiving_topics,
            bots::commands::bot_dm_page,
            bots::commands::bot_dm_retry,
            bots::commands::bot_dm_rebind,
            bots::commands::bots_list_templates,
            bots::commands::bots_create,
            bots::commands::bots_open_home_chat,
            bots::commands::bots_create_topic_chat,
            bots::commands::bots_update,
            bots::commands::bots_reorder,
            bots::commands::bots_delete,
            bots::commands::bots_read_home_doc,
            bots::commands::bots_write_home_doc,
            bots::commands::bots_mark_items_seen,
            bots::commands::bots_list_items,
            bots::commands::bots_get_item_detail,
            bots::commands::bots_save_item,
            bots::commands::bots_comment_item,
            bots::commands::bots_answer_needs_you,
            bots::commands::bots_list_memory_history,
            bots::commands::bots_undo_memory_change,
            bots::commands::bots_run_tidy_up_now,
            im::commands::im_snapshot,
            im::commands::im_create_channel,
            im::commands::im_update_channel,
            im::commands::im_delete_channel,
            im::commands::im_reconnect_channel,
            im::commands::im_test_channel,
            im::commands::im_approve_pairing,
            im::commands::im_reject_pairing,
            im::commands::im_remove_allowed_sender,
            im::commands::im_start_wechat_qr,
            im::commands::im_poll_wechat_qr,
            im::commands::im_start_feishu_qr,
            im::commands::im_poll_feishu_qr,
            im::commands::im_start_qq_qr,
            im::commands::im_poll_qq_qr,
            remote_web::commands::remote_web_snapshot,
            remote_web::commands::remote_web_update_config,
            remote_web::commands::remote_web_create_pairing,
            remote_web::commands::remote_web_copy_master_token,
            remote_web::commands::remote_web_revoke_session,
            remote_web::commands::remote_web_reset_master_token,
            kivio_link::commands::kivio_client_store_read,
            kivio_link::commands::kivio_client_store_write,
            kivio_link::commands::kivio_primary_local_info,
            kivio_link::commands::kivio_primary_local_proof,
            kivio_link::commands::kivio_link_host_snapshot,
            kivio_link::commands::kivio_link_host_update,
            kivio_link::commands::kivio_link_approve_device,
            kivio_link::commands::kivio_link_revoke_device,
            kivio_link::commands::kivio_ssh_environments_list,
            kivio_link::commands::kivio_ssh_environment_connect,
            kivio_link::commands::kivio_ssh_environment_disconnect,
            kivio_link::commands::kivio_preview_tunnels_list,
            kivio_link::commands::kivio_preview_tunnel_open,
            kivio_link::commands::kivio_preview_tunnel_close,
            kivio_link::commands::kivio_tailscale_status,
            kivio_link::commands::kivio_tailscale_serve_set,
            kivio_link::commands::kivio_discover_nearby_devices,
            kivio_link::commands::host_resources_snapshot,
            kivio_link::commands::remote_sign_asset_url,
        ];
            handler(invoke)
        })
        .build(context)
        .expect("error while building tauri application")
        .run(move |app_handle, event| match event {
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Opened { urls } => {
                if let [url] = urls.as_slice() {
                    if let Some(link) = PluginLink::parse(url.as_str()) {
                        plugin_links.send_replace(Some(link));
                    }
                }
            }
            tauri::RunEvent::ExitRequested { api, code, .. } => {
                if code.is_none() {
                    api.prevent_exit();
                } else {
                    // 真正退出：同步排干 MCP 连接池，杀掉所有持久子进程，避免孤儿进程。
                    let voice: State<voice_codex::VoiceCodexService> = app_handle.state();
                    if tauri::async_runtime::block_on(voice.shutdown()).is_err() {
                        eprintln!("Voice cleanup has not completed; keeping the application alive.");
                        api.prevent_exit();
                        return;
                    }
                    shutdown_host_workers(&app_handle.clone().into());
                    #[cfg(target_os = "macos")]
                    app_handle.state::<AppState>().macos_ocr.shutdown();
                    crate::plugins::stop_all_previews();
                }
            }
            // 桌宠只在最终退出时拆掉。ExitRequested 在用户关窗（code 为空）
            // 和子进程清理未完成时都会 prevent_exit，那种路径进程还活着。
            tauri::RunEvent::Exit => {
                let host = host::AppHandle::from(app_handle.clone());
                crate::im::shutdown(&host);
                drop(crate::remote_web::shutdown(&host));
                desktop_pet::shutdown(app_handle);
            }
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen {
                has_visible_windows,
                ..
            } => {
                if !has_visible_windows {
                    if let Err(err) = open_chat_window(app_handle) {
                        eprintln!("Failed to open chat on dock reopen: {err}");
                    }
                } else if let Some(window) = first_visible_user_window(app_handle) {
                    // 已有可见窗口：只把它带到前台，绝不调 open_chat_window——那会把停在
                    // #chat/settings 的用户重置回 #chat，丢失填到一半的配置。
                    let _ = app_handle.set_activation_policy(tauri::ActivationPolicy::Regular);
                    if window.is_minimized().ok().unwrap_or(false) {
                        let _ = window.unminimize();
                    }
                    let _ = window.show();
                    let _ = window.set_focus();
                } else if let Err(err) = open_chat_window(app_handle) {
                    eprintln!("Failed to open chat on dock reopen: {err}");
                }
            }
            _ => {}
        });
}
