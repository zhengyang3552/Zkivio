//! Desktop Tauri IPC command bindings for outer domains (`im`, `kivio_link`, `remote_web`,
//! `external_agents`). Keeps `#[tauri::command]` macro glue out of domain modules so they remain
//! zero-Tauri pure Rust.

use crate::external_agents::commands::{CodexResetResult, ImportSessionRequest};
use crate::external_agents::composer_plugins::ComposerPluginItem;
use crate::external_agents::dsh_plugins::DshPluginEntry;
use crate::external_agents::dsh_profile::DshAgentPresetOption;
use crate::external_agents::installer::InstallInfo;

#[tauri::command]
pub(crate) async fn chat_detect_external_agents(
    app: crate::host::AppHandle,
    state: crate::host::State<'_, crate::state::AppState>,
    force_refresh: Option<bool>,
    conversation_id: Option<String>,
) -> Result<serde_json::Value, String> {
    crate::external_agents::commands::chat_detect_external_agents(
        app,
        state,
        force_refresh,
        conversation_id,
    )
    .await
}

#[tauri::command]
pub(crate) async fn chat_detect_external_agent_models(
    app: crate::host::AppHandle,
    state: crate::host::State<'_, crate::state::AppState>,
    agent_id: String,
    conversation_id: Option<String>,
    project_id: Option<String>,
    force: Option<bool>,
    snapshot_only: Option<bool>,
) -> Result<serde_json::Value, String> {
    crate::external_agents::commands::chat_detect_external_agent_models(
        app,
        state,
        agent_id,
        conversation_id,
        project_id,
        force,
        snapshot_only,
    )
    .await
}

#[tauri::command]
pub(crate) async fn chat_external_cli_account(
    app: crate::host::AppHandle,
    state: crate::host::State<'_, crate::state::AppState>,
    agent_id: String,
    conversation_id: Option<String>,
    project_id: Option<String>,
    mode: Option<crate::external_agents::account::AccountSnapshotMode>,
) -> Result<Option<serde_json::Value>, String> {
    crate::external_agents::commands::chat_external_cli_account(
        app,
        state,
        agent_id,
        conversation_id,
        project_id,
        mode,
    )
    .await
}

#[tauri::command]
pub(crate) async fn chat_external_cli_redeem_codex_reset_credit(
    app: crate::host::AppHandle,
    state: crate::host::State<'_, crate::state::AppState>,
    target: crate::external_agents::account::CodexResetTarget,
    available_count: u64,
) -> Result<CodexResetResult, String> {
    crate::external_agents::commands::chat_external_cli_redeem_codex_reset_credit(
        app,
        state,
        target,
        available_count,
    )
    .await
}

#[tauri::command]
pub(crate) async fn chat_list_external_cli_slash_commands(
    app: crate::host::AppHandle,
    state: crate::host::State<'_, crate::state::AppState>,
    agent_id: String,
    conversation_id: Option<String>,
    project_id: Option<String>,
) -> Result<serde_json::Value, String> {
    crate::external_agents::commands::chat_list_external_cli_slash_commands(
        app,
        state,
        agent_id,
        conversation_id,
        project_id,
    )
    .await
}

#[tauri::command]
pub(crate) async fn chat_list_composer_plugins(
    app: crate::host::AppHandle,
    state: crate::host::State<'_, crate::state::AppState>,
    agent_id: Option<String>,
    conversation_id: Option<String>,
    project_id: Option<String>,
) -> Result<Vec<ComposerPluginItem>, String> {
    crate::external_agents::composer_plugins::chat_list_composer_plugins(
        app,
        state,
        agent_id,
        conversation_id,
        project_id,
    )
    .await
}

#[tauri::command]
pub(crate) fn chat_external_cli_pi_agent_dir() -> Option<String> {
    crate::external_agents::commands::chat_external_cli_pi_agent_dir()
}

#[tauri::command]
pub(crate) async fn chat_external_cli_scan_cc_switch() -> Result<serde_json::Value, String> {
    crate::external_agents::commands::chat_external_cli_scan_cc_switch().await
}

#[tauri::command]
pub(crate) async fn chat_external_cli_import_cc_switch(
    selections: Vec<crate::external_agents::cc_switch::ImportSelection>,
) -> Result<Vec<crate::external_agents::cc_switch::ImportedProvider>, String> {
    crate::external_agents::commands::chat_external_cli_import_cc_switch(selections).await
}

#[tauri::command]
pub(crate) async fn chat_external_cli_fetch_relay_models(
    state: crate::host::State<'_, crate::state::AppState>,
    base_url: String,
    api_key: String,
) -> Result<Vec<String>, String> {
    crate::external_agents::commands::chat_external_cli_fetch_relay_models(state, base_url, api_key)
        .await
}

#[tauri::command]
pub(crate) async fn chat_external_cli_install_info(
    state: crate::host::State<'_, crate::state::AppState>,
    agent_id: String,
) -> Result<InstallInfo, String> {
    crate::external_agents::installer::chat_external_cli_install_info(state, agent_id).await
}

#[tauri::command]
pub(crate) async fn chat_external_cli_install(
    app: crate::host::AppHandle,
    state: crate::host::State<'_, crate::state::AppState>,
    agent_id: String,
    plan_id: String,
) -> Result<crate::external_agents::installer::InstallOutcome, String> {
    crate::external_agents::installer::chat_external_cli_install(app, state, agent_id, plan_id)
        .await
}

#[tauri::command]
pub(crate) fn chat_external_cli_cancel_install_wait(plan_id: String) {
    crate::external_agents::installer::chat_external_cli_cancel_install_wait(plan_id)
}

#[tauri::command]
pub(crate) fn chat_external_cli_open_config_dir(agent_id: String) -> Result<(), String> {
    crate::external_agents::installer::chat_external_cli_open_config_dir(agent_id)
}

#[tauri::command]
pub(crate) async fn chat_pi_extensions_inventory(
) -> Result<crate::external_agents::pi_extensions::PiExtensionInventory, String> {
    crate::external_agents::pi_extensions::chat_pi_extensions_inventory().await
}

#[tauri::command]
pub(crate) fn chat_pi_extension_set_enabled(
    kind: String,
    id: String,
    enabled: bool,
) -> Result<(), String> {
    crate::external_agents::pi_extensions::chat_pi_extension_set_enabled(kind, id, enabled)
}

#[tauri::command]
pub(crate) async fn chat_pi_extension_install(
    source: String,
) -> Result<crate::external_agents::pi_extensions::PiExtensionCommandResult, String> {
    crate::external_agents::pi_extensions::chat_pi_extension_install(source).await
}

#[tauri::command]
pub(crate) async fn chat_pi_extension_update(
    source: Option<String>,
) -> Result<crate::external_agents::pi_extensions::PiExtensionCommandResult, String> {
    crate::external_agents::pi_extensions::chat_pi_extension_update(source).await
}

#[tauri::command]
pub(crate) async fn chat_pi_extension_remove(
    source: String,
) -> Result<crate::external_agents::pi_extensions::PiExtensionCommandResult, String> {
    crate::external_agents::pi_extensions::chat_pi_extension_remove(source).await
}

#[tauri::command]
pub(crate) async fn chat_pi_extension_open(kind: String, id: String) -> Result<(), String> {
    crate::external_agents::pi_extensions::chat_pi_extension_open(kind, id).await
}

#[tauri::command]
pub(crate) fn chat_pi_extensions_open_dir() -> Result<(), String> {
    crate::external_agents::pi_extensions::chat_pi_extensions_open_dir()
}

#[tauri::command]
pub(crate) async fn chat_pi_skills_inventory(
) -> Result<crate::external_agents::pi_skills::PiSkillInventory, String> {
    crate::external_agents::pi_skills::chat_pi_skills_inventory().await
}

#[tauri::command]
pub(crate) async fn chat_pi_skill_set_enabled(
    path: String,
    package_source: Option<String>,
    enabled: bool,
) -> Result<(), String> {
    crate::external_agents::pi_skills::chat_pi_skill_set_enabled(path, package_source, enabled)
        .await
}

#[tauri::command]
pub(crate) fn chat_pi_skill_commands_set_enabled(enabled: bool) -> Result<(), String> {
    crate::external_agents::pi_skills::chat_pi_skill_commands_set_enabled(enabled)
}

#[tauri::command]
pub(crate) fn chat_pi_skill_add_path(path: String) -> Result<(), String> {
    crate::external_agents::pi_skills::chat_pi_skill_add_path(path)
}

#[tauri::command]
pub(crate) fn chat_pi_skill_remove_path(path: String) -> Result<(), String> {
    crate::external_agents::pi_skills::chat_pi_skill_remove_path(path)
}

#[tauri::command]
pub(crate) async fn chat_pi_skill_remove(
    path: String,
    package_source: Option<String>,
) -> Result<(), String> {
    crate::external_agents::pi_skills::chat_pi_skill_remove(path, package_source).await
}

#[tauri::command]
pub(crate) async fn chat_pi_skill_open(
    path: String,
    package_source: Option<String>,
) -> Result<(), String> {
    crate::external_agents::pi_skills::chat_pi_skill_open(path, package_source).await
}

#[tauri::command]
pub(crate) fn chat_pi_skills_open_dir(kind: String) -> Result<(), String> {
    crate::external_agents::pi_skills::chat_pi_skills_open_dir(kind)
}

#[tauri::command]
pub(crate) fn chat_dsh_plugin_settings_get(
) -> Result<crate::external_agents::dsh_plugins::DshPluginSettingsSnapshot, String> {
    crate::external_agents::dsh_plugins::chat_dsh_plugin_settings_get()
}

#[tauri::command]
pub(crate) fn chat_dsh_plugin_settings_save(
    patch: crate::external_agents::dsh_plugins::DshPluginSettingsPatch,
) -> Result<crate::external_agents::dsh_plugins::DshPluginSettingsSnapshot, String> {
    crate::external_agents::dsh_plugins::chat_dsh_plugin_settings_save(patch)
}

#[tauri::command]
pub(crate) async fn chat_dsh_plugin_inventory() -> Result<Vec<DshPluginEntry>, String> {
    crate::external_agents::dsh_plugins::chat_dsh_plugin_inventory().await
}

#[tauri::command]
pub(crate) fn chat_dsh_open_settings_file(app: crate::host::AppHandle) -> Result<(), String> {
    crate::external_agents::dsh_plugins::chat_dsh_open_settings_file(app)
}

#[tauri::command]
pub(crate) fn chat_dsh_official_credential_status(
) -> Result<crate::external_agents::dsh_plugins::DshOfficialCredential, String> {
    crate::external_agents::dsh_plugins::chat_dsh_official_credential_status()
}

#[tauri::command]
pub(crate) fn chat_dsh_official_credential_save(
    api_key: String,
) -> Result<crate::external_agents::dsh_plugins::DshOfficialCredential, String> {
    crate::external_agents::dsh_plugins::chat_dsh_official_credential_save(api_key)
}

#[tauri::command]
pub(crate) fn chat_dsh_native_provider_get(
    id: String,
) -> Result<crate::external_agents::dsh_plugins::DshNativeProviderDetail, String> {
    crate::external_agents::dsh_plugins::chat_dsh_native_provider_get(id)
}

#[tauri::command]
pub(crate) fn chat_dsh_native_provider_delete(id: String) -> Result<(), String> {
    crate::external_agents::dsh_plugins::chat_dsh_native_provider_delete(id)
}

#[tauri::command]
pub(crate) fn chat_dsh_list_agent_presets() -> Vec<DshAgentPresetOption> {
    crate::external_agents::dsh_profile::chat_dsh_list_agent_presets()
}

#[tauri::command]
pub(crate) async fn chat_set_agent_runtime(
    app: crate::host::AppHandle,
    conversation_id: String,
    agent_runtime: crate::chat::types::AgentRuntimeConfig,
) -> Result<serde_json::Value, String> {
    crate::external_agents::commands::chat_set_agent_runtime(app, conversation_id, agent_runtime)
        .await
}

#[tauri::command]
pub(crate) async fn chat_list_importable_cli_sessions(
    app: crate::host::AppHandle,
    project_id: String,
) -> Result<serde_json::Value, String> {
    crate::external_agents::commands::chat_list_importable_cli_sessions(app, project_id).await
}

#[tauri::command]
pub(crate) async fn chat_import_cli_sessions(
    app: crate::host::AppHandle,
    project_id: String,
    items: Vec<ImportSessionRequest>,
) -> Result<serde_json::Value, String> {
    crate::external_agents::commands::chat_import_cli_sessions(app, project_id, items).await
}

#[tauri::command]
pub(crate) fn chat_imported_history_stale(
    app: crate::host::AppHandle,
    conversation_id: String,
) -> bool {
    crate::external_agents::commands::chat_imported_history_stale(app, conversation_id)
}

#[tauri::command]
pub(crate) fn chat_external_native_session_id(
    app: crate::host::AppHandle,
    conversation_id: String,
) -> Option<String> {
    crate::external_agents::commands::chat_external_native_session_id(app, conversation_id)
}

#[tauri::command]
pub(crate) fn im_snapshot(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, crate::im::ImGateway>,
) -> Result<crate::im::types::ImSnapshot, String> {
    crate::im::commands::im_snapshot(app, gateway)
}

#[tauri::command]
pub(crate) fn im_create_channel(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, crate::im::ImGateway>,
    input: crate::im::types::ImChannelCreateInput,
) -> Result<crate::im::types::ImChannelSummary, String> {
    crate::im::commands::im_create_channel(app, gateway, input)
}

#[tauri::command]
pub(crate) fn im_update_channel(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, crate::im::ImGateway>,
    id: String,
    patch: crate::im::types::ImChannelUpdateInput,
) -> Result<crate::im::types::ImChannelSummary, String> {
    crate::im::commands::im_update_channel(app, gateway, id, patch)
}

#[tauri::command]
pub(crate) fn im_delete_channel(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, crate::im::ImGateway>,
    id: String,
) -> Result<(), String> {
    crate::im::commands::im_delete_channel(app, gateway, id)
}

#[tauri::command]
pub(crate) fn im_reconnect_channel(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, crate::im::ImGateway>,
    id: String,
) -> Result<crate::im::types::ImSnapshot, String> {
    crate::im::commands::im_reconnect_channel(app, gateway, id)
}

#[tauri::command]
pub(crate) async fn im_test_channel(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, crate::im::ImGateway>,
    channel_id: Option<String>,
    platform: crate::im::types::ImPlatform,
    secrets: Option<crate::im::types::ImChannelSecrets>,
    platform_options: Option<crate::im::types::ImPlatformOptions>,
) -> Result<crate::im::types::ImTestResult, String> {
    crate::im::commands::im_test_channel(
        app,
        gateway,
        channel_id,
        platform,
        secrets,
        platform_options,
    )
    .await
}

#[tauri::command]
pub(crate) async fn im_approve_pairing(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, crate::im::ImGateway>,
    code: String,
) -> Result<crate::im::types::ImSnapshot, String> {
    crate::im::commands::im_approve_pairing(app, gateway, code).await
}

#[tauri::command]
pub(crate) fn im_reject_pairing(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, crate::im::ImGateway>,
    code: String,
) -> Result<crate::im::types::ImSnapshot, String> {
    crate::im::commands::im_reject_pairing(app, gateway, code)
}

#[tauri::command]
pub(crate) fn im_remove_allowed_sender(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, crate::im::ImGateway>,
    channel_id: String,
    sender_id: String,
) -> Result<crate::im::types::ImSnapshot, String> {
    crate::im::commands::im_remove_allowed_sender(app, gateway, channel_id, sender_id)
}

#[tauri::command]
pub(crate) async fn im_start_wechat_qr(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, crate::im::ImGateway>,
    platform_options: Option<crate::im::types::ImPlatformOptions>,
) -> Result<crate::im::types::ImQrStartResult, String> {
    crate::im::commands::im_start_wechat_qr(app, gateway, platform_options).await
}

#[tauri::command]
pub(crate) async fn im_poll_wechat_qr(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, crate::im::ImGateway>,
    session_id: String,
) -> Result<crate::im::types::ImQrPollResult, String> {
    crate::im::commands::im_poll_wechat_qr(app, gateway, session_id).await
}

#[tauri::command]
pub(crate) async fn im_start_feishu_qr(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, crate::im::ImGateway>,
    platform_options: Option<crate::im::types::ImPlatformOptions>,
) -> Result<crate::im::types::ImQrStartResult, String> {
    crate::im::commands::im_start_feishu_qr(app, gateway, platform_options).await
}

#[tauri::command]
pub(crate) async fn im_poll_feishu_qr(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, crate::im::ImGateway>,
    session_id: String,
) -> Result<crate::im::types::ImQrPollResult, String> {
    crate::im::commands::im_poll_feishu_qr(app, gateway, session_id).await
}

#[tauri::command]
pub(crate) async fn im_start_qq_qr(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, crate::im::ImGateway>,
) -> Result<crate::im::types::ImQrStartResult, String> {
    crate::im::commands::im_start_qq_qr(app, gateway).await
}

#[tauri::command]
pub(crate) async fn im_poll_qq_qr(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, crate::im::ImGateway>,
    session_id: String,
) -> Result<crate::im::types::ImQrPollResult, String> {
    crate::im::commands::im_poll_qq_qr(app, gateway, session_id).await
}

#[tauri::command]
pub(crate) fn remote_web_snapshot(
    gateway: crate::host::State<'_, std::sync::Arc<crate::remote_web::RemoteWebGateway>>,
) -> Result<crate::remote_web::types::RemoteWebSnapshot, String> {
    crate::remote_web::commands::remote_web_snapshot(gateway)
}

#[tauri::command]
pub(crate) async fn remote_web_update_config(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, std::sync::Arc<crate::remote_web::RemoteWebGateway>>,
    config: crate::remote_web::types::RemoteWebConfig,
) -> Result<crate::remote_web::types::RemoteWebSnapshot, String> {
    crate::remote_web::commands::remote_web_update_config(app, gateway, config).await
}

#[tauri::command]
pub(crate) fn remote_web_create_pairing(
    gateway: crate::host::State<'_, std::sync::Arc<crate::remote_web::RemoteWebGateway>>,
    preferred_base_url: Option<String>,
    bind_to_session_key: Option<bool>,
    bound_thumbprint: Option<String>,
) -> Result<crate::remote_web::types::RemoteWebPairingInfo, String> {
    crate::remote_web::commands::remote_web_create_pairing(
        gateway,
        preferred_base_url,
        bind_to_session_key,
        bound_thumbprint,
    )
}

#[tauri::command]
pub(crate) fn remote_web_copy_master_token(app: crate::host::AppHandle) -> Result<(), String> {
    crate::remote_web::commands::remote_web_copy_master_token(app)
}

#[tauri::command]
pub(crate) fn remote_web_revoke_session(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, std::sync::Arc<crate::remote_web::RemoteWebGateway>>,
    session_id: uuid::Uuid,
) -> Result<crate::remote_web::types::RemoteWebSnapshot, String> {
    crate::remote_web::commands::remote_web_revoke_session(app, gateway, session_id)
}

#[tauri::command]
pub(crate) fn remote_web_reset_master_token(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, std::sync::Arc<crate::remote_web::RemoteWebGateway>>,
) -> Result<crate::remote_web::types::RemoteWebSnapshot, String> {
    crate::remote_web::commands::remote_web_reset_master_token(app, gateway)
}

#[tauri::command]
pub(crate) fn kivio_client_store_read(
    app: crate::host::AppHandle,
    key: String,
) -> Result<Option<String>, String> {
    crate::kivio_link::commands::kivio_client_store_read(app, key)
}

#[tauri::command]
pub(crate) fn kivio_client_store_write(
    app: crate::host::AppHandle,
    key: String,
    value: Option<String>,
) -> Result<(), String> {
    crate::kivio_link::commands::kivio_client_store_write(app, key, value)
}

#[tauri::command]
pub(crate) async fn kivio_primary_local_info(
    app: crate::host::AppHandle,
) -> Result<crate::kivio_link::ownership::PrimaryLocalBootstrap, String> {
    crate::kivio_link::commands::kivio_primary_local_info(app).await
}

#[tauri::command]
pub(crate) fn kivio_primary_local_proof(
    app: crate::host::AppHandle,
    client: crate::host::State<'_, crate::kivio_link::ownership::PrimaryLocalBootstrap>,
    method: String,
    url: String,
) -> Result<String, String> {
    crate::kivio_link::commands::kivio_primary_local_proof(app, client, method, url)
}

#[tauri::command]
pub(crate) fn kivio_link_host_snapshot(
    gateway: crate::host::State<'_, std::sync::Arc<crate::remote_web::RemoteWebGateway>>,
) -> Result<crate::kivio_link::tunnel::KivioLinkHostSnapshot, String> {
    crate::kivio_link::commands::kivio_link_host_snapshot(gateway)
}

#[tauri::command]
pub(crate) async fn kivio_link_host_update(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, std::sync::Arc<crate::remote_web::RemoteWebGateway>>,
    config: crate::kivio_link::tunnel::KivioLinkHostUpdateInput,
) -> Result<crate::kivio_link::tunnel::KivioLinkHostSnapshot, String> {
    crate::kivio_link::commands::kivio_link_host_update(app, gateway, config).await
}

#[tauri::command]
pub(crate) fn kivio_link_approve_device(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, std::sync::Arc<crate::remote_web::RemoteWebGateway>>,
    thumbprint_or_code: String,
) -> Result<crate::kivio_link::tunnel::KivioLinkHostSnapshot, String> {
    crate::kivio_link::commands::kivio_link_approve_device(app, gateway, thumbprint_or_code)
}

#[tauri::command]
pub(crate) fn kivio_link_revoke_device(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, std::sync::Arc<crate::remote_web::RemoteWebGateway>>,
    thumbprint: String,
) -> Result<crate::kivio_link::tunnel::KivioLinkHostSnapshot, String> {
    crate::kivio_link::commands::kivio_link_revoke_device(app, gateway, thumbprint)
}

#[tauri::command]
pub(crate) async fn kivio_ssh_environments_list(
    client: crate::host::State<'_, crate::kivio_link::ClientTunnels>,
) -> Result<Vec<crate::kivio_link::ssh_and_preview::DesktopSshEnvironmentConnection>, String> {
    crate::kivio_link::commands::kivio_ssh_environments_list(client).await
}

#[tauri::command]
pub(crate) async fn kivio_ssh_environment_connect(
    client: crate::host::State<'_, crate::kivio_link::ClientTunnels>,
    target: crate::kivio_link::ssh_and_preview::DesktopSshEnvironmentTarget,
) -> Result<crate::kivio_link::ssh_and_preview::DesktopSshEnvironmentConnection, String> {
    crate::kivio_link::commands::kivio_ssh_environment_connect(client, target).await
}

#[tauri::command]
pub(crate) async fn kivio_ssh_environment_disconnect(
    client: crate::host::State<'_, crate::kivio_link::ClientTunnels>,
    connection_id: String,
) -> Result<bool, String> {
    crate::kivio_link::commands::kivio_ssh_environment_disconnect(client, connection_id).await
}

#[tauri::command]
pub(crate) fn kivio_preview_tunnels_list(
    client: crate::host::State<'_, crate::kivio_link::ClientTunnels>,
) -> Result<Vec<crate::kivio_link::ssh_and_preview::PreviewTunnelInfo>, String> {
    crate::kivio_link::commands::kivio_preview_tunnels_list(client)
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub(crate) async fn kivio_preview_tunnel_open(
    client: crate::host::State<'_, crate::kivio_link::ClientTunnels>,
    environment_id: String,
    remote_port: Option<u16>,
    local_port: Option<u16>,
    mode: Option<String>,
    preview_ws_url: Option<String>,
    bearer_token: Option<String>,
    dpop_token: Option<String>,
) -> Result<crate::kivio_link::ssh_and_preview::PreviewTunnelInfo, String> {
    crate::kivio_link::commands::kivio_preview_tunnel_open(
        client,
        environment_id,
        remote_port,
        local_port,
        mode,
        preview_ws_url,
        bearer_token,
        dpop_token,
    )
    .await
}

#[tauri::command]
pub(crate) async fn kivio_preview_tunnel_close(
    client: crate::host::State<'_, crate::kivio_link::ClientTunnels>,
    tunnel_id: String,
) -> Result<bool, String> {
    crate::kivio_link::commands::kivio_preview_tunnel_close(client, tunnel_id).await
}

#[tauri::command]
pub(crate) async fn kivio_pinned_tls_connect(
    client: crate::host::State<'_, crate::kivio_link::ClientTunnels>,
    remote_http_base_url: String,
    tls_fingerprint: String,
) -> Result<crate::kivio_link::lan_tls::DesktopPinnedTlsProxyInfo, String> {
    crate::kivio_link::commands::kivio_pinned_tls_connect(
        client,
        remote_http_base_url,
        tls_fingerprint,
    )
    .await
}

#[tauri::command]
pub(crate) async fn kivio_pinned_tls_disconnect(
    client: crate::host::State<'_, crate::kivio_link::ClientTunnels>,
    proxy_id: String,
) -> Result<bool, String> {
    crate::kivio_link::commands::kivio_pinned_tls_disconnect(client, proxy_id).await
}

#[tauri::command]
pub(crate) async fn kivio_tailscale_status(
    gateway: crate::host::State<'_, std::sync::Arc<crate::remote_web::RemoteWebGateway>>,
) -> Result<crate::kivio_link::environment::TailscaleStatusInfo, String> {
    crate::kivio_link::commands::kivio_tailscale_status(gateway).await
}

#[tauri::command]
pub(crate) async fn kivio_tailscale_serve_set(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, std::sync::Arc<crate::remote_web::RemoteWebGateway>>,
    enabled: bool,
) -> Result<crate::kivio_link::environment::TailscaleStatusInfo, String> {
    crate::kivio_link::commands::kivio_tailscale_serve_set(app, gateway, enabled).await
}

#[tauri::command]
pub(crate) async fn kivio_discover_nearby_devices(
    gateway: crate::host::State<'_, std::sync::Arc<crate::remote_web::RemoteWebGateway>>,
) -> Result<Vec<crate::kivio_link::discovery::DiscoveredDevice>, String> {
    crate::kivio_link::commands::kivio_discover_nearby_devices(gateway).await
}

#[tauri::command]
pub(crate) fn host_resources_snapshot() -> crate::kivio_link::environment::HostResourcesSnapshot {
    crate::kivio_link::commands::host_resources_snapshot()
}

#[tauri::command]
pub(crate) fn remote_sign_asset_url(
    app: crate::host::AppHandle,
    gateway: crate::host::State<'_, std::sync::Arc<crate::remote_web::RemoteWebGateway>>,
    path: String,
    download: Option<bool>,
) -> Result<crate::kivio_link::assets::SignedAssetUrlResult, String> {
    crate::kivio_link::commands::remote_sign_asset_url(app, gateway, path, download)
}
