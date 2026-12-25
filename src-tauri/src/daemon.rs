//! Window-independent execution host. The main thread owns startup, shutdown
//! and the exit code. No secondary event loop drives the HTTP or Chat runtime.
use crate::{
    app_data, chat,
    host::{self, ensure_async_runtime, Manager},
    host_lifecycle::*,
    host_startup, host_wiring, im, kivio_link, path_env, remote_web, state, usage,
};
use std::process::ExitCode;

pub fn run_headless_daemon(opts: kivio_link::cli::UpOptions) -> ExitCode {
    host_wiring::install_all_hosts();
    let (data_dir, owner, config) = match kivio_link::cli::prepare_headless_up(&opts) {
        Ok(prepared) => prepared,
        Err((code, err)) => {
            eprintln!("Error: {err}");
            return code;
        }
    };
    app_data::set_app_data_dir_override(data_dir.clone());
    #[cfg(target_os = "macos")]
    path_env::enrich_path_macos();
    #[cfg(target_os = "windows")]
    path_env::enrich_path_windows();
    path_env::ensure_utf8_locale();

    let runtime = ensure_async_runtime();
    let _enter = runtime.enter();
    let app = host::AppHandle::new(data_dir);
    let outcome = serve(&app, owner, config, opts);
    // Close network ingress first. Retain the lease until every worker has drained.
    let _owner = remote_web::shutdown(&app);
    im::shutdown(&app);
    if app.try_state::<state::AppState>().is_some() {
        shutdown_host_workers(&app);
    }
    match outcome {
        Ok(code) => ExitCode::from(code.clamp(0, 255) as u8),
        Err(error) => {
            eprintln!("Kivio host failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn serve(
    app: &host::AppHandle,
    guard: kivio_link::ownership::ServerOwnershipGuard,
    remote_cfg: remote_web::types::RemoteWebConfig,
    opts: kivio_link::cli::UpOptions,
) -> Result<i32, Box<dyn std::error::Error>> {
    let app_data_dir = guard.state_dir().to_owned();
    #[cfg(unix)]
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    #[cfg(unix)]
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;

    host_startup::recover_data(&app_data_dir, Some(&guard))?;
    let settings = load_runtime_settings(app, Some(&guard))?;
    let usage_dir = usage::usage_dir(app).unwrap_or_else(|_| app_data_dir.join("usage"));
    install_runtime(app, settings, usage_dir);
    chat::gc::sweep_conversation_side_artifacts(app);
    install_host_work(app, &app_data_dir, Some(&guard))?;
    let gateway = install_host_services(app, &app_data_dir, guard, "headless")?;
    let bound = host::async_runtime::block_on(gateway.start_with_override_config(remote_cfg))
        .map_err(std::io::Error::other)?;
    start_host_workers(app);
    let env_id = gateway
        .kivio_link()
        .descriptor_service()
        .environment_id()
        .to_owned();
    println!(
        "Kivio Headless Server v{} running\n  Environment ID: {}\n  Data Dir:       {}\n  HTTP Endpoint:  http://{}\n  WS Endpoint:    ws://{}/ws/v1",
        env!("CARGO_PKG_VERSION"),
        env_id,
        app_data_dir.display(),
        bound,
        bound,
    );

    if opts.link || opts.cloud_token.is_some() || opts.for_email.is_some() || opts.label.is_some() {
        let gateway_for_link = std::sync::Arc::clone(&gateway);
        let connector = std::sync::Arc::clone(gateway.kivio_link().connector());
        let update = kivio_link::tunnel::KivioLinkHostUpdateInput {
            enabled: Some(true),
            relay_url: opts
                .relay_url
                .or_else(|| std::env::var("KIVIO_LINK_URL").ok()),
            label: opts.label,
            require_connect_device_approval: None,
            hold_webhooks_while_offline: None,
            notifications_enabled: None,
            cloud_token: opts
                .cloud_token
                .or_else(|| std::env::var("KIVIO_LINK_TOKEN").ok()),
            cloud_email: None,
            expected_cloud_user_id: None,
            for_email: opts.for_email,
            unlink: None,
        };
        host::async_runtime::spawn(async move {
            gateway_for_link.ensure_for_kivio_link().await;
            match connector.update_host_config(update).await {
                Ok(snap) => {
                    if !snap.enabled {
                        gateway_for_link.stop_hidden_loopback_if_idle().await;
                    } else {
                        gateway_for_link.reconcile_kivio_link_listeners().await;
                    }
                    if let Some(pending) = snap.pending_host_request {
                        println!(
                            "Kivio Link waiting for approval ({}): verification code {}",
                            pending.email, pending.verification_code
                        );
                    } else if snap.linked {
                        println!("Kivio Link active ({})", snap.relay_url);
                    }
                }
                Err(err) => {
                    gateway_for_link.stop_hidden_loopback_if_idle().await;
                    eprintln!("Kivio Link setup warning: {err}");
                }
            }
        });
    }

    host::async_runtime::block_on(async {
        #[cfg(unix)]
        tokio::select! {
            code = app.wait_for_exit() => Ok(code),
            _ = term.recv() => Ok(0),
            _ = interrupt.recv() => Ok(0),
        }
        #[cfg(not(unix))]
        tokio::select! {
            code = app.wait_for_exit() => Ok(code),
            result = tokio::signal::ctrl_c() => { result?; Ok(0) }
        }
    })
}
