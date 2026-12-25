//! Single source of truth for cross-device command authorization, privilege tiers,
//! receipt requirements, and pure parameter guards.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use kivio_host_core::settings::{hotkey_bindings_changed, ChatMcpServer, Settings};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::kivio_link::auth::{AuthSessionMethod, AuthenticatedEnvironmentSession};

pub use super::backend::PolicyErrorCode;
use super::backend::{ApiError, ApiResult};

/// Authorization tier required by a host command.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandTier {
    /// Physical desktop hardware / window / OS-only operations (never RPC-dispatched).
    LocalPhysicalOnly,
    /// Host-administrator operations (`PrimaryLocal` / local CLI or local desktop IPC).
    LocalAdminOnly,
    /// Daily chat, projects/Git read-only, bots, IM status, and ordinary preferences.
    SessionBasic,
    /// Privileged host development / workspace mutation requiring ES256 DPoP + `environment:full`
    /// (or `LocalAdmin`).
    OwnerFullDevice,
}

impl CommandTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LocalPhysicalOnly => "local_physical_only",
            Self::LocalAdminOnly => "local_admin_only",
            Self::SessionBasic => "session_basic",
            Self::OwnerFullDevice => "owner_full_device",
        }
    }
}

/// Effective trust tier derived from an authenticated Remote Web / Kivio Link session.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionTier {
    /// Authenticated local host-admin (`PrimaryLocal` or local CLI over loopback).
    LocalAdmin,
    /// Verified ES256 DPoP session carrying `environment:full` and a bound key thumbprint.
    OwnerFullDevice,
    /// Same-origin browser session authenticated with an `HttpOnly; SameSite=Strict` cookie.
    SessionBasic,
    /// Restricted or non-full-scope authenticated session (e.g. `access:write` / `access:read`).
    Scoped,
}

impl SessionTier {
    pub fn from_session(session: &AuthenticatedEnvironmentSession) -> Self {
        if session.is_local_admin() && session.method == AuthSessionMethod::LocalAdminBearer {
            return Self::LocalAdmin;
        }
        if session.method == AuthSessionMethod::Dpop
            && session
                .scopes
                .iter()
                .any(|scope| scope == "environment:full")
            && session
                .proof_key_thumbprint
                .as_deref()
                .is_some_and(|key| !key.is_empty())
        {
            return Self::OwnerFullDevice;
        }
        if session.method == AuthSessionMethod::Cookie {
            return Self::SessionBasic;
        }
        Self::Scoped
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LocalAdmin => "local_admin",
            Self::OwnerFullDevice => "owner_full_device",
            Self::SessionBasic => "session_basic",
            Self::Scoped => "scoped",
        }
    }

    pub const fn is_full_device_or_admin(self) -> bool {
        matches!(self, Self::LocalAdmin | Self::OwnerFullDevice)
    }
}

/// Whether a command requires, optionally accepts, or forbids an idempotency `commandId` receipt.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptRequirement {
    Forbidden,
    Optional,
    Required,
}

/// Authoritative policy metadata for one host command.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommandPolicy {
    pub name: &'static str,
    pub tier: CommandTier,
    pub is_read_only: bool,
    pub receipt: ReceiptRequirement,
    pub requires_full_scope: bool,
    pub rpc_dispatched: bool,
}

const fn policy(
    name: &'static str,
    tier: CommandTier,
    is_read_only: bool,
    receipt: ReceiptRequirement,
    requires_full_scope: bool,
    rpc_dispatched: bool,
) -> CommandPolicy {
    CommandPolicy {
        name,
        tier,
        is_read_only,
        receipt,
        requires_full_scope,
        rpc_dispatched,
    }
}

const fn local_physical(name: &'static str, is_read_only: bool) -> CommandPolicy {
    policy(
        name,
        CommandTier::LocalPhysicalOnly,
        is_read_only,
        ReceiptRequirement::Forbidden,
        true,
        false,
    )
}

const fn local_admin_rpc(name: &'static str, is_read_only: bool) -> CommandPolicy {
    policy(
        name,
        CommandTier::LocalAdminOnly,
        is_read_only,
        ReceiptRequirement::Optional,
        true,
        true,
    )
}

const fn local_admin_ipc(name: &'static str, is_read_only: bool) -> CommandPolicy {
    policy(
        name,
        CommandTier::LocalAdminOnly,
        is_read_only,
        ReceiptRequirement::Forbidden,
        true,
        false,
    )
}

const fn session_basic(name: &'static str, is_read_only: bool) -> CommandPolicy {
    policy(
        name,
        CommandTier::SessionBasic,
        is_read_only,
        ReceiptRequirement::Optional,
        false,
        true,
    )
}

const fn session_basic_full_scope(
    name: &'static str,
    is_read_only: bool,
    receipt: ReceiptRequirement,
) -> CommandPolicy {
    policy(
        name,
        CommandTier::SessionBasic,
        is_read_only,
        receipt,
        true,
        true,
    )
}

const fn session_basic_receipt_required(name: &'static str) -> CommandPolicy {
    policy(
        name,
        CommandTier::SessionBasic,
        false,
        ReceiptRequirement::Required,
        false,
        true,
    )
}

const fn owner_full_device(
    name: &'static str,
    is_read_only: bool,
    receipt: ReceiptRequirement,
) -> CommandPolicy {
    policy(
        name,
        CommandTier::OwnerFullDevice,
        is_read_only,
        receipt,
        true,
        true,
    )
}

/// Complete registry of every Tauri IPC command and Remote-Web-only RPC command.
///
/// Every command added to `src-tauri/src/lib.rs` (`tauri::generate_handler!`) or to
/// Remote Web RPC dispatch must be registered here with its exact tier, read/write
/// classification, receipt rule, scope requirement, and dispatchability flag.
pub const COMMAND_POLICIES: &[CommandPolicy] = &[
    // ── LocalPhysicalOnly (desktop window / hardware / OS / clipboard / OAuth / proof) ──
    local_physical("provider_oauth_start", false),
    local_physical("provider_oauth_poll", true),
    local_physical("provider_oauth_cancel", false),
    local_physical("provider_oauth_chatgpt_accounts", true),
    local_physical("provider_oauth_disconnect", false),
    local_physical("connector_oauth_connect", false),
    local_physical("connector_oauth_cancel", false),
    local_physical("chat_window_apply_mica", false),
    local_physical("chat_window_set_material_appearance", false),
    local_physical("chat_window_set_opaque", false),
    local_physical("chat_traffic_light_center_y", true),
    local_physical("chat_report_notification_view", false),
    local_physical("chat_remember_last_route", false),
    local_physical("set_translate_card_size", false),
    local_physical("open_settings_window", false),
    local_physical("close_translator_window", false),
    local_physical("chat_protocol_subscribe", true),
    local_physical("chat_open_conversation_popout", false),
    local_physical("chat_focus_conversation_popout", false),
    local_physical("chat_close_conversation_popout", false),
    local_physical("chat_list_conversation_popouts", true),
    local_physical("show_device_notification", false),
    local_physical("resolve_translation_target_lang", true),
    local_physical("translate_text", false),
    local_physical("commit_translation", false),
    local_physical("explain_read_image", true),
    local_physical("lens_read_freeze_frame", true),
    local_physical("lens_read_image", true),
    local_physical("lens_list_windows", true),
    local_physical("lens_capture_window", false),
    local_physical("lens_capture_region", false),
    local_physical("lens_register_annotated_image", false),
    local_physical("lens_copy_image_to_clipboard", false),
    local_physical("lens_save_annotated_png", false),
    local_physical("lens_ask", false),
    local_physical("lens_send_to_chat", false),
    local_physical("lens_send_history_to_chat", false),
    local_physical("lens_translate", false),
    local_physical("lens_translate_text", false),
    local_physical("lens_replace_translate", false),
    local_physical("lens_cancel_stream", false),
    local_physical("lens_focus_webview", false),
    local_physical("lens_close", false),
    local_physical("lens_set_escape_guard", false),
    local_physical("lens_take_reset_payload", false),
    local_physical("lens_set_floating", false),
    local_physical("lens_animate_floating", false),
    local_physical("take_lens_selection", false),
    local_physical("lens_commit_image_to_history", false),
    local_physical("lens_delete_history_image", false),
    local_physical("rapidocr_status", true),
    local_physical("rapidocr_install", false),
    local_physical("replace_translation_pack_status", true),
    local_physical("replace_translation_pack_install", false),
    local_physical("open_external", false),
    local_physical("open_local_file", false),
    local_physical("reveal_local_file", false),
    local_physical("open_data_url_file", false),
    local_physical("open_html_preview", false),
    local_physical("open_html_render", false),
    local_physical("get_permission_status", true),
    local_physical("open_permission_settings", false),
    local_physical("chat_project_open_folder", false),
    local_physical("chat_artifact_action", false),
    local_physical("chat_open_attachment", false),
    local_physical("chat_reveal_attachment", false),
    local_physical("chat_open_generated_artifact", false),
    local_physical("chat_reveal_generated_artifact", false),
    local_physical("chat_external_cli_open_config_dir", false),
    local_physical("chat_pi_extension_open", false),
    local_physical("chat_pi_extensions_open_dir", false),
    local_physical("chat_pi_skill_open", false),
    local_physical("chat_pi_skills_open_dir", false),
    local_physical("chat_dsh_open_settings_file", false),
    local_physical("chat_memory_open_folder", false),
    local_physical("notes_open_folder", false),
    local_physical("chat_skills_open_folder", false),
    local_physical("kb_open_source", false),
    local_physical("dock_fs_open_path", false),
    local_physical("dock_open_in_editor", false),
    local_physical("dock_available_editors", true),
    local_physical("bots_open_page_in_browser", false),
    local_physical("chat_read_clipboard_files", true),
    local_physical("chat_read_clipboard", true),
    local_physical("chat_write_clipboard_text", false),
    local_physical("remote_web_copy_master_token", false),
    local_physical("kivio_primary_local_proof", true),
    local_physical("download_update_asset", false),
    local_physical("install_update_and_quit", false),
    local_physical("chat_take_external_sends", false),
    local_physical("chat_ack_external_send", false),
    local_physical("chat_renew_external_sends", false),
    local_physical("chat_release_external_sends", false),
    local_physical("dock_preview_control", false),
    local_physical("dock_workspace_watch_set", false),
    local_physical("computer_control_check", true),
    local_physical("computer_control_status", true),
    local_physical("computer_control_install", false),
    local_physical("computer_control_update", false),
    // ── LocalAdminOnly (RPC-dispatched for PrimaryLocal / local CLI) ────────
    local_admin_rpc("kivio_primary_local_info", true),
    local_admin_rpc("kivio_link_host_snapshot", true),
    local_admin_rpc("kivio_client_store_read", true),
    local_admin_rpc("kivio_ssh_environments_list", true),
    local_admin_rpc("kivio_preview_tunnels_list", true),
    local_admin_rpc("remote_web_create_pairing", false),
    local_admin_rpc("remote_web_update_config", false),
    local_admin_rpc("remote_web_revoke_session", false),
    local_admin_rpc("remote_web_reset_master_token", false),
    local_admin_rpc("kivio_link_host_update", false),
    local_admin_rpc("kivio_link_approve_device", false),
    local_admin_rpc("kivio_link_revoke_device", false),
    local_admin_rpc("kivio_client_store_write", false),
    local_admin_rpc("kivio_ssh_environment_connect", false),
    local_admin_rpc("kivio_ssh_environment_disconnect", false),
    local_admin_rpc("kivio_preview_tunnel_open", false),
    local_admin_rpc("kivio_preview_tunnel_close", false),
    // ── LocalAdminOnly (desktop-IPC-only host administration, never RPC-dispatched) ──
    local_admin_ipc("webdav_load", true),
    local_admin_ipc("webdav_save", false),
    local_admin_ipc("webdav_test", false),
    local_admin_ipc("webdav_list", true),
    local_admin_ipc("webdav_upload", false),
    local_admin_ipc("webdav_download", false),
    local_admin_ipc("webdav_release", false),
    local_admin_ipc("webdav_delete", false),
    local_admin_ipc("export_settings", false),
    local_admin_ipc("import_settings", false),
    local_admin_ipc("export_chat_backup", false),
    local_admin_ipc("restore_chat_backup", false),
    local_admin_ipc("merge_chat_backup", false),
    local_admin_ipc("get_cache_storage_summary", true),
    local_admin_ipc("clear_app_caches", false),
    local_admin_ipc("media_station_export", false),
    local_admin_ipc("chat_export_conversation_markdown", false),
    local_admin_ipc("chat_export_set_backup", false),
    local_admin_ipc("chat_import_set_backup", false),
    local_admin_ipc("automation_export", false),
    local_admin_ipc("automation_import", false),
    local_admin_ipc("bots_vault_list", true),
    local_admin_ipc("bots_vault_upsert", false),
    local_admin_ipc("bots_vault_delete", false),
    local_admin_ipc("chat_import_external_conversation", false),
    local_admin_ipc("chat_create_builder_conversation", false),
    local_admin_ipc("chat_clone_project", false),
    local_admin_ipc("workspace_board_create_workspace", false),
    local_admin_ipc("chat_list_importable_cli_sessions", true),
    local_admin_ipc("chat_import_cli_sessions", false),
    local_admin_ipc("chat_external_cli_redeem_codex_reset_credit", false),
    local_admin_ipc("chat_external_cli_pi_agent_dir", true),
    local_admin_ipc("chat_external_cli_scan_cc_switch", true),
    local_admin_ipc("chat_external_cli_import_cc_switch", false),
    local_admin_ipc("chat_external_cli_fetch_relay_models", true),
    local_admin_ipc("chat_external_cli_install_info", true),
    local_admin_ipc("chat_external_cli_install", false),
    local_admin_ipc("chat_external_cli_cancel_install_wait", false),
    local_admin_ipc("chat_pi_extensions_inventory", true),
    local_admin_ipc("chat_pi_extension_set_enabled", false),
    local_admin_ipc("chat_pi_extension_install", false),
    local_admin_ipc("chat_pi_extension_update", false),
    local_admin_ipc("chat_pi_extension_remove", false),
    local_admin_ipc("chat_pi_skills_inventory", true),
    local_admin_ipc("chat_pi_skill_set_enabled", false),
    local_admin_ipc("chat_pi_skill_commands_set_enabled", false),
    local_admin_ipc("chat_pi_skill_add_path", false),
    local_admin_ipc("chat_pi_skill_remove_path", false),
    local_admin_ipc("chat_pi_skill_remove", false),
    local_admin_ipc("chat_dsh_plugin_settings_get", true),
    local_admin_ipc("chat_dsh_plugin_settings_save", false),
    local_admin_ipc("chat_dsh_plugin_inventory", true),
    local_admin_ipc("chat_dsh_official_credential_status", true),
    local_admin_ipc("chat_dsh_official_credential_save", false),
    local_admin_ipc("chat_dsh_native_provider_get", true),
    local_admin_ipc("chat_dsh_native_provider_delete", false),
    local_admin_ipc("chat_dsh_list_agent_presets", true),
    local_admin_ipc("chat_mcp_test_server", false),
    local_admin_ipc("chat_mcp_import_json", false),
    local_admin_ipc("chat_cli_import_scan", true),
    local_admin_ipc("chat_mcp_reload_server", false),
    local_admin_ipc("plugin_packages_describe", true),
    local_admin_ipc("plugin_marketplaces_describe", true),
    local_admin_ipc("plugin_marketplaces_add", false),
    local_admin_ipc("plugin_marketplaces_refresh", false),
    local_admin_ipc("plugin_marketplaces_remove", false),
    local_admin_ipc("plugin_marketplaces_install", false),
    local_admin_ipc("plugin_packages_import", false),
    local_admin_ipc("plugin_packages_set_enabled", false),
    local_admin_ipc("plugin_packages_remove", false),
    local_admin_ipc("workflow_hooks_get", true),
    local_admin_ipc("workflow_hooks_save", false),
    local_admin_ipc("plugins_install_brief", true),
    local_admin_ipc("plugins_run_official_install", false),
    local_admin_ipc("plugins_set_enabled", false),
    local_admin_ipc("plugins_uninstall", false),
    local_admin_ipc("notes_dir_path", true),
    local_admin_ipc("scheduled_task_webhook_issue", false),
    local_admin_ipc("scheduled_task_webhook_revoke", false),
    local_admin_ipc("chat_skills_import", false),
    local_admin_ipc("chat_skills_uninstall", false),
    local_admin_ipc("chat_skills_install_from_url", false),
    local_admin_ipc("kb_create_library", false),
    local_admin_ipc("kb_rename_library", false),
    local_admin_ipc("kb_delete_library", false),
    local_admin_ipc("kb_delete_document", false),
    local_admin_ipc("kb_retrieval_test", true),
    local_admin_ipc("kb_upload_document", false),
    local_admin_ipc("kb_import_url", false),
    local_admin_ipc("kb_reindex_library", false),
    local_admin_ipc("kb_update_embedding", false),
    local_admin_ipc("kb_set_embed_batch_size", false),
    local_admin_ipc("im_start_wechat_qr", false),
    local_admin_ipc("im_poll_wechat_qr", true),
    local_admin_ipc("im_start_feishu_qr", false),
    local_admin_ipc("im_poll_feishu_qr", true),
    local_admin_ipc("im_start_qq_qr", false),
    local_admin_ipc("im_poll_qq_qr", true),
    local_admin_ipc("kivio_tailscale_status", true),
    local_admin_ipc("kivio_tailscale_serve_set", false),
    local_admin_ipc("kivio_discover_nearby_devices", true),
    local_admin_ipc("kivio_pinned_tls_connect", false),
    local_admin_ipc("kivio_pinned_tls_disconnect", false),
    // ── SessionBasic (Remote Web daily workbench) ───────────────────────────
    // Settings, system info, previews & peer hooks
    session_basic("get_settings", true),
    session_basic("save_settings", false),
    session_basic("get_default_prompt_templates", true),
    session_basic("set_favorite_models", false),
    session_basic("mark_release_highlights_seen", false),
    session_basic("list_system_fonts", true),
    session_basic("get_model_database", true),
    session_basic("update_model_database", false),
    session_basic("remote_web_snapshot", true),
    session_basic("remote_sign_asset_url", true),
    session_basic("host_resources_snapshot", true),
    owner_full_device("kivio_peer_settings", false, ReceiptRequirement::Optional),
    owner_full_device(
        "kivio_peer_client_pairing",
        false,
        ReceiptRequirement::Optional,
    ),
    session_basic("kivio_peer_thread_relay", false),
    session_basic("kivio_peer_handoff", false),
    session_basic("create_html_preview", false),
    session_basic("release_html_preview", false),
    session_basic("fetch_models", false),
    session_basic("test_provider_connection", false),
    session_basic("test_web_search", false),
    session_basic("network_proxy_test", false),
    session_basic("check_github_latest_release", true),
    session_basic("usage_get_stats", true),
    session_basic("usage_clear", false),
    session_basic("usage_sync_cli", false),
    session_basic("get_request_debug_records", true),
    session_basic("clear_request_debug_records", false),
    session_basic("provider_oauth_account", true),
    session_basic("provider_oauth_usage", true),
    policy(
        "kivio_command_status",
        CommandTier::SessionBasic,
        true,
        ReceiptRequirement::Forbidden,
        false,
        true,
    ),
    // Chat protocol, catalog, conversations, messages, goals & subagents
    session_basic("chat_sync_state", true),
    session_basic("chat_get_conversations", true),
    session_basic("chat_get_conversation_summaries", true),
    session_basic("chat_search_conversations", true),
    session_basic("chat_query_conversations", true),
    session_basic("chat_get_conversation", true),
    session_basic("chat_get_conversation_window", true),
    session_basic("chat_mark_conversation_viewed", false),
    session_basic("chat_get_conversation_directory", true),
    session_basic("chat_get_conversation_page", true),
    session_basic("chat_get_tool_result", true),
    session_basic("chat_get_turn_diff", true),
    session_basic("chat_create_conversation", false),
    session_basic("chat_get_delegated_task", true),
    session_basic("chat_get_delegation_projection", true),
    session_basic("chat_get_pending_delegation_parents", true),
    session_basic("chat_cancel_delegated_task", false),
    session_basic("chat_list_background_tasks", true),
    session_basic("chat_clear_finished_background_tasks", false),
    session_basic("chat_stop_external_background_task", false),
    session_basic("chat_kill_background_command", false),
    session_basic("chat_get_assistants", true),
    session_basic("chat_create_assistant", false),
    session_basic("chat_update_assistant", false),
    session_basic("chat_duplicate_assistant", false),
    session_basic("chat_delete_assistant", false),
    session_basic("device_project_identities", true),
    session_basic("device_pending_interactions", true),
    session_basic("chat_get_projects", true),
    session_basic("chat_reorder_projects", false),
    session_basic("chat_create_project", false),
    session_basic("chat_update_project", false),
    session_basic("chat_delete_project", false),
    session_basic("chat_get_sets", true),
    session_basic("chat_reorder_sets", false),
    session_basic("chat_create_set", false),
    session_basic("chat_update_set", false),
    session_basic("chat_delete_set", false),
    session_basic("chat_get_conversation_pins", true),
    session_basic("chat_set_conversation_pins", false),
    session_basic("chat_delete_conversation", false),
    session_basic("chat_update_conversation", false),
    session_basic("chat_regenerate_title", false),
    session_basic("chat_optimize_prompt", false),
    session_basic("chat_bulk_update_conversations", false),
    session_basic("chat_bulk_delete_conversations", false),
    session_basic("chat_thinking_capabilities_for_model", true),
    session_basic("chat_update_message", false),
    session_basic("chat_delete_message", false),
    session_basic("chat_set_group_selection", false),
    session_basic("chat_get_branches", true),
    session_basic("chat_switch_branch", false),
    session_basic("chat_reply_with_model", false),
    session_basic("chat_regenerate_message", false),
    session_basic("chat_rewind_to_message", false),
    session_basic("chat_fork_conversation", false),
    session_basic("chat_get_context_stats", true),
    session_basic("chat_compress_context", false),
    session_basic("chat_clear_context", false),
    session_basic("chat_set_agent_plan_mode", false),
    session_basic("chat_execute_agent_plan", false),
    session_basic("chat_get_goal", true),
    session_basic("chat_start_goal", false),
    session_basic("chat_edit_goal", false),
    session_basic("chat_pause_goal", false),
    session_basic("chat_resume_goal", false),
    session_basic("chat_cancel_goal", false),
    session_basic("chat_set_goal_user_queue_pending", false),
    session_basic("chat_continue_goal", false),
    session_basic("chat_send_message", false),
    session_basic("chat_cancel_stream", false),
    session_basic_full_scope("chat_stop_run", false, ReceiptRequirement::Required),
    session_basic_full_scope("chat_consent_run", false, ReceiptRequirement::Required),
    session_basic_full_scope("mobile_catalog", true, ReceiptRequirement::Optional),
    session_basic("chat_confirm_tool_call", false),
    session_basic("chat_respond_session_consent", false),
    session_basic("chat_submit_user_choice", false),
    session_basic("chat_steer_message", false),
    session_basic("chat_follow_up_message", false),
    session_basic("chat_side_ask_stream", false),
    session_basic("chat_side_ask_cancel", false),
    session_basic("chat_subagent_snapshot", true),
    session_basic("chat_subagent_waiting", true),
    session_basic("chat_subagent_roles", true),
    session_basic("chat_subagent_open", false),
    session_basic("chat_subagent_send", false),
    session_basic("chat_subagent_kill", false),
    session_basic("chat_subagent_park", false),
    session_basic("chat_subagent_transcript", true),
    session_basic("chat_subagent_activity", true),
    session_basic("chat_read_attachment", true),
    session_basic("chat_artifacts_list", true),
    session_basic("chat_save_pasted_image", false),
    session_basic("chat_save_pasted_attachment", false),
    session_basic("chat_inspect_attachment_paths", true),
    session_basic("chat_detect_external_agents", true),
    session_basic("chat_detect_external_agent_models", true),
    session_basic("chat_external_cli_account", true),
    session_basic("chat_list_external_cli_slash_commands", true),
    session_basic("chat_set_agent_runtime", false),
    session_basic("chat_list_composer_plugins", true),
    session_basic("chat_session_skills", true),
    session_basic("chat_skills_list", true),
    session_basic("chat_skills_read", true),
    session_basic("chat_mcp_list_tools", true),
    session_basic("chat_mcp_server_status", true),
    session_basic("chat_mcp_list_tool_defs", true),
    session_basic("chat_mcp_warmup", false),
    session_basic("chat_imported_history_stale", true),
    session_basic("chat_external_native_session_id", true),
    session_basic("chat_memory_get", true),
    session_basic("chat_memory_save", false),
    session_basic("mcp_app_load_resource", true),
    session_basic("mcp_app_call_tool", false),
    // Bots, notifications, Web Push & Bot DMs
    session_basic("bots_get_snapshot", true),
    session_basic("bots_get_usage", true),
    session_basic("bots_list_pages", true),
    session_basic("bots_open_page_preview", true),
    session_basic("bots_delete_page", false),
    session_basic("bots_get_peer_request", true),
    session_basic("bots_transfer_return", false),
    session_basic_full_scope("bots_transfer_host", false, ReceiptRequirement::Optional),
    session_basic_full_scope("device_notifications", true, ReceiptRequirement::Optional),
    session_basic_full_scope(
        "device_notifications_read",
        false,
        ReceiptRequirement::Optional,
    ),
    session_basic_full_scope("device_push_key", true, ReceiptRequirement::Optional),
    session_basic_full_scope("device_push_subscribe", false, ReceiptRequirement::Optional),
    session_basic_full_scope(
        "device_push_unsubscribe",
        false,
        ReceiptRequirement::Optional,
    ),
    session_basic("bots_list_templates", true),
    session_basic("bots_create", false),
    session_basic("bots_open_home_chat", false),
    session_basic("bots_create_topic_chat", false),
    session_basic("bots_update", false),
    session_basic("bots_reorder", false),
    session_basic("bots_delete", false),
    session_basic("bots_read_home_doc", true),
    session_basic("bots_write_home_doc", false),
    session_basic("bots_list_items", true),
    session_basic("bots_mark_items_seen", false),
    session_basic("bots_get_item_detail", true),
    session_basic("bots_save_item", false),
    session_basic("bots_comment_item", false),
    session_basic("bots_answer_needs_you", false),
    session_basic("bots_list_memory_history", true),
    session_basic("bots_undo_memory_change", false),
    session_basic("bots_run_tidy_up_now", false),
    session_basic_full_scope("bot_groups", true, ReceiptRequirement::Optional),
    session_basic_full_scope("bot_group_post", false, ReceiptRequirement::Required),
    session_basic("bot_group_rooms_list", true),
    session_basic("bot_group_room_page", true),
    session_basic("bot_group_room_create", false),
    session_basic("bot_group_room_update", false),
    session_basic("bot_group_rooms_reorder", false),
    session_basic("bot_group_room_delete", false),
    session_basic("bot_group_room_send", false),
    session_basic("bot_group_room_stop", false),
    session_basic("bot_group_room_continue", false),
    session_basic("bot_group_thread_create", false),
    session_basic("bot_group_thread_rename", false),
    session_basic("bot_group_thread_delete", false),
    session_basic("bot_dm_contacts", true),
    session_basic("bot_dm_receiving_topics", true),
    session_basic("bot_dm_page", true),
    session_basic("bot_dm_retry", false),
    session_basic("bot_dm_rebind", false),
    // IM channels
    session_basic("im_snapshot", true),
    session_basic("im_create_channel", false),
    session_basic("im_update_channel", false),
    session_basic("im_delete_channel", false),
    session_basic("im_reconnect_channel", false),
    session_basic("im_test_channel", false),
    session_basic("im_approve_pairing", false),
    session_basic("im_reject_pairing", false),
    session_basic("im_remove_allowed_sender", false),
    // Scheduled tasks
    session_basic("scheduled_tasks_snapshot", true),
    session_basic("scheduled_task_save", false),
    session_basic("scheduled_task_delete", false),
    session_basic("scheduled_task_set_enabled", false),
    session_basic("scheduled_task_runs", true),
    session_basic("scheduled_task_run_now", false),
    session_basic("scheduled_task_preview", true),
    session_basic("scheduled_task_run_delete", false),
    session_basic("scheduled_task_cancel_run", false),
    session_basic("scheduled_tasks_runs_dashboard", true),
    session_basic("scheduled_task_webhook_status", true),
    // Automations
    session_basic("automation_list", true),
    session_basic("automation_get", true),
    session_basic("automation_save", false),
    session_basic("automation_delete", false),
    session_basic("automation_set_enabled", false),
    session_basic("automation_run", false),
    session_basic("automation_test_node", false),
    session_basic("automation_validate", true),
    session_basic_full_scope("automation_cancel_run", false, ReceiptRequirement::Required),
    session_basic("automation_cancel", false),
    session_basic("automation_active_run", true),
    session_basic("automation_runs_list", true),
    session_basic("automation_run_get", true),
    session_basic("chat_workflow_runs", true),
    // Workspace board & read-only Dock
    session_basic("workspace_board_snapshot", true),
    session_basic("workspace_board_project_git", true),
    session_basic("workspace_board_update_config", false),
    session_basic("workspace_board_update_items", false),
    session_basic("dock_resolve_cwd", true),
    session_basic("dock_capabilities", true),
    session_basic("dock_project_repositories", true),
    session_basic("dock_project_icon", true),
    session_basic("dock_fs_list", true),
    session_basic("dock_fs_search", true),
    session_basic("dock_fs_page", true),
    session_basic("dock_fs_read", true),
    session_basic("dock_git_status", true),
    session_basic("dock_git_snapshot", true),
    session_basic("dock_git_diff", true),
    session_basic("dock_git_log", true),
    session_basic("dock_git_commit_diff", true),
    session_basic("dock_git_branches", true),
    session_basic("dock_git_diff_stat", true),
    session_basic("dock_pr_list", true),
    session_basic("dock_pr_links", true),
    session_basic("dock_pr_detail", true),
    // Knowledge Base (read-only), Notes, Market, Plugins (read-only) & Media Station
    session_basic("kb_list_libraries", true),
    session_basic("kb_list_documents", true),
    session_basic("notes_list", true),
    session_basic("notes_search", true),
    session_basic("notes_read", true),
    session_basic("notes_create", false),
    session_basic("notes_update", false),
    session_basic("notes_delete", false),
    session_basic("notes_trash_list", true),
    session_basic("notes_restore", false),
    session_basic("notes_folders_list", true),
    session_basic("notes_folder_create", false),
    session_basic("notes_folder_rename", false),
    session_basic("notes_folder_delete", false),
    session_basic("market_snapshot", true),
    session_basic_receipt_required("market_refresh"),
    session_basic_receipt_required("market_install"),
    session_basic_receipt_required("market_uninstall"),
    session_basic_receipt_required("market_set_enabled"),
    session_basic("plugins_list", true),
    session_basic("plugins_list_cached", true),
    session_basic("plugin_packages_list", true),
    session_basic("plugin_marketplaces_list", true),
    session_basic("media_station_list", true),
    session_basic("media_station_read", true),
    session_basic("media_station_reference", true),
    session_basic("media_station_start", false),
    session_basic("media_station_cancel", false),
    session_basic("media_station_resume", false),
    session_basic("media_station_delete", false),
    // ── OwnerFullDevice (privileged development / workspace / terminal commands) ──
    owner_full_device("dock_fs_create", false, ReceiptRequirement::Required),
    owner_full_device("dock_fs_write", false, ReceiptRequirement::Required),
    owner_full_device("dock_fs_move", false, ReceiptRequirement::Required),
    owner_full_device("dock_fs_rename", false, ReceiptRequirement::Required),
    owner_full_device("dock_fs_delete", false, ReceiptRequirement::Required),
    owner_full_device("dock_git_init", false, ReceiptRequirement::Required),
    owner_full_device("dock_git_stage", false, ReceiptRequirement::Required),
    owner_full_device("dock_git_stage_all", false, ReceiptRequirement::Required),
    owner_full_device("dock_git_unstage", false, ReceiptRequirement::Required),
    owner_full_device("dock_git_unstage_all", false, ReceiptRequirement::Required),
    owner_full_device("dock_git_discard", false, ReceiptRequirement::Required),
    owner_full_device("dock_git_discard_all", false, ReceiptRequirement::Required),
    owner_full_device("dock_git_commit", false, ReceiptRequirement::Required),
    owner_full_device("dock_git_push", false, ReceiptRequirement::Required),
    owner_full_device("dock_git_pull", false, ReceiptRequirement::Required),
    owner_full_device(
        "dock_git_publish_readiness",
        true,
        ReceiptRequirement::Forbidden,
    ),
    owner_full_device("dock_git_publish", false, ReceiptRequirement::Required),
    owner_full_device(
        "dock_git_switch_branch",
        false,
        ReceiptRequirement::Required,
    ),
    owner_full_device(
        "dock_git_create_branch",
        false,
        ReceiptRequirement::Required,
    ),
    owner_full_device(
        "dock_git_add_to_gitignore",
        false,
        ReceiptRequirement::Required,
    ),
    owner_full_device("dock_pr_checkout", false, ReceiptRequirement::Required),
    owner_full_device("dock_pr_create", false, ReceiptRequirement::Required),
    owner_full_device("dock_pr_watch", false, ReceiptRequirement::Required),
    owner_full_device("dock_project_preview", false, ReceiptRequirement::Forbidden),
    owner_full_device(
        "chat_create_conversation_worktree",
        false,
        ReceiptRequirement::Required,
    ),
    owner_full_device(
        "chat_generate_commit_message",
        false,
        ReceiptRequirement::Required,
    ),
    owner_full_device("dock_terminal_create", false, ReceiptRequirement::Required),
    owner_full_device("dock_terminal_read", true, ReceiptRequirement::Forbidden),
    owner_full_device("dock_terminal_write", false, ReceiptRequirement::Forbidden),
    owner_full_device("dock_terminal_resize", false, ReceiptRequirement::Forbidden),
    owner_full_device("dock_terminal_close", false, ReceiptRequirement::Required),
];

static COMMAND_POLICY_INDEX: LazyLock<HashMap<&'static str, &'static CommandPolicy>> =
    LazyLock::new(|| {
        let mut map = HashMap::with_capacity(COMMAND_POLICIES.len());
        for entry in COMMAND_POLICIES {
            let prev = map.insert(entry.name, entry);
            debug_assert!(
                prev.is_none(),
                "duplicate command policy entry for `{}`",
                entry.name
            );
        }
        map
    });

/// Looks up the authoritative policy metadata for `cmd`.
pub fn command_policy(cmd: &str) -> Option<&'static CommandPolicy> {
    COMMAND_POLICY_INDEX.get(cmd).copied()
}

/// Central authorization gate for Remote Web HTTP & WebSocket RPC commands.
///
/// Enforces command tier, dispatchability, scope ceiling, write access, and Web Push
/// caller constraints in one place, returning structured 403 `ApiError` values.
pub fn authorize_rpc_command(
    cmd: &str,
    session: &AuthenticatedEnvironmentSession,
) -> ApiResult<&'static CommandPolicy> {
    let Some(policy) = command_policy(cmd) else {
        return Err(ApiError::policy_denied(format!(
            "Command `{cmd}` is not permitted in Remote Web"
        )));
    };
    let tier = SessionTier::from_session(session);
    match policy.tier {
        CommandTier::LocalPhysicalOnly => {
            return Err(ApiError::local_only(format!(
                "Command `{cmd}` is only available on the local desktop host"
            )));
        }
        CommandTier::LocalAdminOnly => {
            if tier != SessionTier::LocalAdmin {
                return Err(ApiError::local_admin_only(format!(
                    "Command `{cmd}` requires local administrator access on the host"
                )));
            }
            if !policy.rpc_dispatched {
                return Err(ApiError::local_only(format!(
                    "Command `{cmd}` is only available on the local desktop host"
                )));
            }
        }
        CommandTier::OwnerFullDevice => {
            if !tier.is_full_device_or_admin() {
                return Err(ApiError::requires_full_device(format!(
                    "Command `{cmd}` requires a verified full-device session"
                )));
            }
            if !policy.rpc_dispatched {
                return Err(ApiError::local_only(format!(
                    "Command `{cmd}` is only available on the local desktop host"
                )));
            }
        }
        CommandTier::SessionBasic => {
            if !policy.rpc_dispatched {
                return Err(ApiError::local_only(format!(
                    "Command `{cmd}` is only available on the local desktop host"
                )));
            }
            if matches!(
                policy.name,
                "device_push_key" | "device_push_subscribe" | "device_push_unsubscribe"
            ) && (tier == SessionTier::LocalAdmin || session.is_local_admin())
            {
                return Err(ApiError::policy_denied(
                    "Web Push registration is only available to remote client sessions",
                ));
            }
            if policy.requires_full_scope && tier == SessionTier::Scoped {
                return Err(ApiError::requires_full_device(format!(
                    "Command `{cmd}` requires full environment access"
                )));
            }
        }
    }
    if !policy.is_read_only && !session.has_write_access() {
        return Err(ApiError::policy_denied(format!(
            "Command `{cmd}` requires write access"
        )));
    }
    Ok(policy)
}

/// Identifies the authorized developer session owner for privileged workspace / git / terminal commands.
/// Full control requires a verified device key (or local admin); a browser cookie never conveys shell access.
pub fn development_owner(session: &AuthenticatedEnvironmentSession) -> Option<&str> {
    match SessionTier::from_session(session) {
        SessionTier::LocalAdmin => Some("admin"),
        SessionTier::OwnerFullDevice => session
            .proof_key_thumbprint
            .as_deref()
            .filter(|key| !key.is_empty()),
        SessionTier::SessionBasic | SessionTier::Scoped => None,
    }
}

/// Typed dispatcher key for privileged `OwnerFullDevice` development commands.
/// New commands cannot be routed by matching a prefix alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DevelopmentCommand {
    DockFsCreate,
    DockFsWrite,
    DockFsMove,
    DockFsRename,
    DockFsDelete,
    DockGitInit,
    DockGitStage,
    DockGitStageAll,
    DockGitUnstage,
    DockGitUnstageAll,
    DockGitDiscard,
    DockGitDiscardAll,
    DockGitCommit,
    DockGitPush,
    DockGitPull,
    DockGitPublishReadiness,
    DockGitPublish,
    DockGitSwitchBranch,
    DockGitCreateBranch,
    DockGitAddToGitignore,
    DockPrCheckout,
    DockPrCreate,
    DockPrWatch,
    DockProjectPreview,
    ChatCreateConversationWorktree,
    ChatGenerateCommitMessage,
    DockTerminalCreate,
    DockTerminalRead,
    DockTerminalWrite,
    DockTerminalResize,
    DockTerminalClose,
}

impl DevelopmentCommand {
    pub const ALL: &'static [Self] = &[
        Self::DockFsCreate,
        Self::DockFsWrite,
        Self::DockFsMove,
        Self::DockFsRename,
        Self::DockFsDelete,
        Self::DockGitInit,
        Self::DockGitStage,
        Self::DockGitStageAll,
        Self::DockGitUnstage,
        Self::DockGitUnstageAll,
        Self::DockGitDiscard,
        Self::DockGitDiscardAll,
        Self::DockGitCommit,
        Self::DockGitPush,
        Self::DockGitPull,
        Self::DockGitPublishReadiness,
        Self::DockGitPublish,
        Self::DockGitSwitchBranch,
        Self::DockGitCreateBranch,
        Self::DockGitAddToGitignore,
        Self::DockPrCheckout,
        Self::DockPrCreate,
        Self::DockPrWatch,
        Self::DockProjectPreview,
        Self::ChatCreateConversationWorktree,
        Self::ChatGenerateCommitMessage,
        Self::DockTerminalCreate,
        Self::DockTerminalRead,
        Self::DockTerminalWrite,
        Self::DockTerminalResize,
        Self::DockTerminalClose,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DockFsCreate => "dock_fs_create",
            Self::DockFsWrite => "dock_fs_write",
            Self::DockFsMove => "dock_fs_move",
            Self::DockFsRename => "dock_fs_rename",
            Self::DockFsDelete => "dock_fs_delete",
            Self::DockGitInit => "dock_git_init",
            Self::DockGitStage => "dock_git_stage",
            Self::DockGitStageAll => "dock_git_stage_all",
            Self::DockGitUnstage => "dock_git_unstage",
            Self::DockGitUnstageAll => "dock_git_unstage_all",
            Self::DockGitDiscard => "dock_git_discard",
            Self::DockGitDiscardAll => "dock_git_discard_all",
            Self::DockGitCommit => "dock_git_commit",
            Self::DockGitPush => "dock_git_push",
            Self::DockGitPull => "dock_git_pull",
            Self::DockGitPublishReadiness => "dock_git_publish_readiness",
            Self::DockGitPublish => "dock_git_publish",
            Self::DockGitSwitchBranch => "dock_git_switch_branch",
            Self::DockGitCreateBranch => "dock_git_create_branch",
            Self::DockGitAddToGitignore => "dock_git_add_to_gitignore",
            Self::DockPrCheckout => "dock_pr_checkout",
            Self::DockPrCreate => "dock_pr_create",
            Self::DockPrWatch => "dock_pr_watch",
            Self::DockProjectPreview => "dock_project_preview",
            Self::ChatCreateConversationWorktree => "chat_create_conversation_worktree",
            Self::ChatGenerateCommitMessage => "chat_generate_commit_message",
            Self::DockTerminalCreate => "dock_terminal_create",
            Self::DockTerminalRead => "dock_terminal_read",
            Self::DockTerminalWrite => "dock_terminal_write",
            Self::DockTerminalResize => "dock_terminal_resize",
            Self::DockTerminalClose => "dock_terminal_close",
        }
    }

    pub fn parse(cmd: &str) -> Option<Self> {
        if !cmd.starts_with("dock_")
            && !matches!(
                cmd,
                "chat_create_conversation_worktree" | "chat_generate_commit_message"
            )
        {
            return None;
        }
        Self::deserialize(serde::de::value::StrDeserializer::<serde::de::value::Error>::new(cmd))
            .ok()
    }

    pub fn requires_receipt(self) -> bool {
        command_policy(self.as_str())
            .is_some_and(|policy| policy.receipt == ReceiptRequirement::Required)
    }
}

pub fn has_native_channel_arg(value: &Value) -> bool {
    match value {
        Value::String(text) => text.starts_with("__CHANNEL__:"),
        Value::Array(values) => values.iter().any(has_native_channel_arg),
        Value::Object(values) => values.values().any(has_native_channel_arg),
        _ => false,
    }
}

pub fn private_asset(relative: &Path) -> bool {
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
pub fn allowed_asset(relative: &Path) -> bool {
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

pub fn canonical_file(path: &Path) -> ApiResult<PathBuf> {
    let path = path
        .canonicalize()
        .map_err(|_| ApiError::policy_denied("File path is not an accessible regular file"))?;
    path.is_file()
        .then_some(path)
        .ok_or_else(|| ApiError::policy_denied("File path must reference a regular file"))
}

pub fn is_valid_pasted_file(path: &Path) -> bool {
    let Ok(paste_dir) = std::env::temp_dir().join("kivio-chat-paste").canonicalize() else {
        return false;
    };
    path.parent() == Some(paste_dir.as_path())
        && path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("paste-"))
}

pub fn validate_pasted_paths(paths: &[Value]) -> ApiResult<()> {
    if paths.is_empty() {
        return Ok(());
    }
    for path in paths {
        let path = path
            .as_str()
            .ok_or_else(|| ApiError::policy_denied("Attachment path must be a string"))?;
        let path = canonical_file(Path::new(path))?;
        if !is_valid_pasted_file(&path) {
            return Err(ApiError::policy_denied(
                "Attachment path must reference a pasted temporary file",
            ));
        }
    }
    Ok(())
}

pub fn validate_media_reference_paths_in(paths: &[Value], data_root: &Path) -> ApiResult<()> {
    if paths.is_empty() {
        return Ok(());
    }
    for path in paths {
        let path = path
            .as_str()
            .ok_or_else(|| ApiError::policy_denied("Media reference path must be a string"))?;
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
            return Err(ApiError::policy_denied(
                "Media reference path is outside permitted directories",
            ));
        }
    }
    Ok(())
}

fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = raw.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

fn resolve_boundary_path(path: &Path) -> ApiResult<PathBuf> {
    if let Ok(canonical) = path.canonicalize() {
        return Ok(strip_windows_verbatim_prefix(&canonical));
    }
    if path.symlink_metadata().is_ok() {
        return Err(ApiError::policy_denied(
            "Directory path cannot be resolved safely",
        ));
    }
    let mut suffix = Vec::new();
    let mut cursor = Some(path);
    while let Some(current) = cursor {
        if let Ok(canonical) = current.canonicalize() {
            if !canonical.is_dir() {
                return Err(ApiError::policy_denied(
                    "Directory path traverses a non-directory entry",
                ));
            }
            let mut resolved = strip_windows_verbatim_prefix(&canonical);
            for part in suffix.into_iter().rev() {
                resolved.push(part);
            }
            return Ok(resolved);
        }
        if current.symlink_metadata().is_ok() {
            return Err(ApiError::policy_denied(
                "Directory path traverses an unresolvable link",
            ));
        }
        match current.file_name() {
            Some(name) => {
                suffix.push(name.to_os_string());
                cursor = current.parent();
            }
            None => break,
        }
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            other => normalized.push(other.as_os_str()),
        }
    }
    Ok(strip_windows_verbatim_prefix(&normalized))
}

fn path_starts_with_boundary(path: &Path, prefix: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut path_parts = path.components();
        for prefix_part in prefix.components() {
            let Some(part) = path_parts.next() else {
                return false;
            };
            if !part
                .as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&prefix_part.as_os_str().to_string_lossy())
            {
                return false;
            }
        }
        true
    }
    #[cfg(not(windows))]
    {
        path.starts_with(prefix)
    }
}

/// Validates a host directory path (e.g. project `rootPath` or `native_tools.working_directory`)
/// for privileged remote callers.
///
/// Rejects empty paths, relative paths, `..` traversal, broken links, existing non-directories,
/// and any path equal to, inside, or enclosing `data_root` (`app_data_dir()`).
pub fn validate_project_root_path(root_path: &Path, data_root: &Path) -> ApiResult<()> {
    let raw = root_path.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiError::policy_denied("Project root path cannot be empty"));
    }
    if trimmed.starts_with(r"\\?\")
        || trimmed.starts_with(r"\\.\")
        || trimmed.starts_with("//?/")
        || trimmed.starts_with("//./")
    {
        return Err(ApiError::policy_denied(
            "Project root path cannot use Windows verbatim or device namespace prefixes",
        ));
    }
    if !root_path.is_absolute() {
        return Err(ApiError::policy_denied(
            "Project root path must be an absolute path",
        ));
    }
    if root_path.components().any(|part| match part {
        Component::ParentDir => true,
        Component::Normal(segment) => segment == "..",
        #[cfg(windows)]
        Component::Prefix(prefix) => matches!(
            prefix.kind(),
            std::path::Prefix::Verbatim(_)
                | std::path::Prefix::VerbatimUNC(_, _)
                | std::path::Prefix::VerbatimDisk(_)
                | std::path::Prefix::DeviceNS(_)
        ),
        _ => false,
    }) {
        return Err(ApiError::policy_denied(
            "Project root path cannot contain parent directory traversal or device prefixes",
        ));
    }
    let resolved_root = resolve_boundary_path(root_path)?;
    let resolved_data = resolve_boundary_path(data_root)?;
    if resolved_root.symlink_metadata().is_ok() && !resolved_root.is_dir() {
        return Err(ApiError::policy_denied(
            "Project root path must be a directory",
        ));
    }
    if path_starts_with_boundary(&resolved_root, &resolved_data)
        || path_starts_with_boundary(&resolved_data, &resolved_root)
    {
        return Err(ApiError::policy_denied(
            "Project root path cannot reside inside or enclose Kivio's application data directory",
        ));
    }
    Ok(())
}

pub fn mcp_servers_security_changed(current: &[ChatMcpServer], next: &[ChatMcpServer]) -> bool {
    let current_by_id: HashMap<&str, &ChatMcpServer> = current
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

pub fn settings_security_changed(current: &Settings, next: &Settings) -> bool {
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

/// Tier-aware settings mutation guard.
///
/// - `LocalAdmin`: unrestricted.
/// - `launch_at_startup` and global desktop hotkey changes: always `local_only` for non-admin.
/// - Security-sensitive host settings (approval policies, MCP/LSP servers, hooks,
///   `native_tools.working_directory`, MCP search URLs): `requires_full_device` for
///   `SessionBasic`/`Scoped`; allowed for `OwnerFullDevice` while still validating that a changed
///   `native_tools.working_directory` stays outside `data_root`.
pub fn validate_settings_change(
    current: &Settings,
    next: &Settings,
    tier: SessionTier,
    data_root: &Path,
) -> ApiResult<()> {
    if tier == SessionTier::LocalAdmin {
        return Ok(());
    }
    if current.launch_at_startup != next.launch_at_startup {
        return Err(ApiError::local_only(
            "Changing launch-at-startup is only available on the local desktop host",
        ));
    }
    if hotkey_bindings_changed(current, next) {
        return Err(ApiError::local_only(
            "Changing global desktop hotkeys is only available on the local desktop host",
        ));
    }
    if settings_security_changed(current, next) {
        if !tier.is_full_device_or_admin() {
            return Err(ApiError::requires_full_device(
                "Modifying tool permissions, MCP/LSP servers, hooks, or working directory requires a verified full-device session",
            ));
        }
        let curr_wd = current.chat_tools.native_tools.working_directory.trim();
        let next_wd = next.chat_tools.native_tools.working_directory.trim();
        if !next_wd.is_empty() && next_wd != curr_wd {
            validate_project_root_path(Path::new(next_wd), data_root)?;
        }
    }
    Ok(())
}

pub fn create_project_args_forbidden(args: &Value) -> bool {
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

/// Tier-aware guard for `chat_create_project`.
pub fn validate_create_project_args_for_tier(
    args: &Value,
    tier: SessionTier,
    data_root: &Path,
) -> ApiResult<()> {
    if tier == SessionTier::LocalAdmin || !create_project_args_forbidden(args) {
        return Ok(());
    }
    if !tier.is_full_device_or_admin() {
        return Err(ApiError::requires_full_device(
            "Registering a project root directory requires a verified full-device session",
        ));
    }
    let raw_root = args.get("rootPath").or_else(|| args.get("root_path"));
    match raw_root {
        Some(Value::String(text)) if !text.trim().is_empty() => {
            validate_project_root_path(Path::new(text.trim()), data_root)
        }
        Some(Value::Null) | None => Err(ApiError::policy_denied(
            "Project root path is required when creating a project directory",
        )),
        _ => Err(ApiError::policy_denied("Invalid project root path")),
    }
}

pub fn update_project_root_path_changed(args: &Value, current_root: Option<&str>) -> bool {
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

/// Tier-aware guard for `chat_update_project` root-path mutations.
pub fn validate_update_project_args_for_tier(
    args: &Value,
    current_root: Option<&str>,
    tier: SessionTier,
    data_root: &Path,
) -> ApiResult<()> {
    if tier == SessionTier::LocalAdmin || !update_project_root_path_changed(args, current_root) {
        return Ok(());
    }
    if !tier.is_full_device_or_admin() {
        return Err(ApiError::requires_full_device(
            "Changing a project root directory requires a verified full-device session",
        ));
    }
    let raw_root = args.get("rootPath").or_else(|| args.get("root_path"));
    match raw_root {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(text)) if text.trim().is_empty() => Ok(()),
        Some(Value::String(text)) => validate_project_root_path(Path::new(text.trim()), data_root),
        Some(_) => Err(ApiError::policy_denied("Invalid project root path")),
    }
}

pub fn is_host_privileged_automation_node(node_type: &str) -> bool {
    matches!(
        node_type,
        "action.command" | "action.file" | "action.clipboard"
    )
}

pub fn scheduled_task_precheck_forbidden_raw(
    next: Option<(&str, u32)>,
    existing: Option<(&str, u32)>,
) -> bool {
    fn normalize(pc: Option<(&str, u32)>) -> Option<(&str, u32)> {
        pc.map(|(cmd, timeout)| (cmd.trim(), timeout))
            .filter(|(cmd, _)| !cmd.is_empty())
    }
    match normalize(next) {
        None => false,
        Some(next_pc) => Some(next_pc) != normalize(existing),
    }
}

pub fn bot_watch_path_allowed(requested: &Path, resolved: &Path, home: &Path) -> bool {
    resolved
        .strip_prefix(home)
        .is_ok_and(|relative| !private_asset(relative))
        && !requested
            .file_name()
            .is_some_and(|name| private_asset(Path::new(name)))
}

fn normalize_im_platform_key(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "imessage" => Some("imessage"),
        "onebot" => Some("onebot"),
        "mattermost" => Some("mattermost"),
        "matrix" => Some("matrix"),
        "feishu" => Some("feishu"),
        "lark" => Some("lark"),
        "wecom" => Some("wecom"),
        "wechat" => Some("wechat"),
        "qq" => Some("qq"),
        "telegram" => Some("telegram"),
        "dingtalk" => Some("dingtalk"),
        "discord" => Some("discord"),
        "slack" => Some("slack"),
        "kook" => Some("kook"),
        _ => None,
    }
}

/// Tier-aware validator for IM channel creation/update/test payloads.
///
/// - `imessage` / `imessageDbPath`: always `local_only` for non-`LocalAdmin` (including `OwnerFullDevice`).
/// - `im_test_channel` platform mismatch: `policy_denied`.
/// - Self-hosted `onebot`/`mattermost`/`matrix` `serverUrl` changes: `requires_full_device` for
///   `SessionBasic`/`Scoped`, allowed for `OwnerFullDevice`/`LocalAdmin`.
pub fn validate_im_channel_json_for_tier(
    cmd: &str,
    input: &Value,
    existing_platform: Option<&str>,
    existing_server_url: Option<&str>,
    tier: SessionTier,
) -> ApiResult<()> {
    if tier == SessionTier::LocalAdmin {
        return Ok(());
    }
    let submitted_platform = input
        .get("platform")
        .and_then(Value::as_str)
        .and_then(normalize_im_platform_key);
    let stored_platform = existing_platform.and_then(normalize_im_platform_key);
    if submitted_platform == Some("imessage") || stored_platform == Some("imessage") {
        return Err(ApiError::local_only(
            "macOS iMessage channel configuration is only available on the local desktop host",
        ));
    }
    if cmd == "im_test_channel"
        && stored_platform.is_some()
        && stored_platform != submitted_platform
    {
        return Err(ApiError::policy_denied(
            "IM channel test platform does not match the stored channel",
        ));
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
        return Err(ApiError::local_only(
            "macOS iMessage database path is only available on the local desktop host",
        ));
    }
    if !tier.is_full_device_or_admin() {
        if let Some(platform @ ("onebot" | "mattermost" | "matrix")) = platform {
            let previous = (stored_platform == Some(platform))
                .then_some(existing_server_url)
                .flatten();
            for options in options {
                for key in ["serverUrl", "server_url"] {
                    if let Some(value) = options.get(key) {
                        if value.as_str().is_none_or(|url| Some(url) != previous) {
                            return Err(ApiError::requires_full_device(
                                "Configuring self-hosted IM server URLs requires a verified full-device session",
                            ));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kivio_link::auth::{
        SUBJECT_ADMIN_BOOTSTRAP, SUBJECT_BROWSER_COOKIE, SUBJECT_ONE_TIME_TOKEN,
    };
    use axum::http::StatusCode;
    use kivio_host_core::settings::HookDef;
    use serde_json::json;
    use std::collections::HashSet;
    use uuid::Uuid;

    fn local_admin_session() -> AuthenticatedEnvironmentSession {
        AuthenticatedEnvironmentSession {
            session_id: Uuid::new_v4(),
            subject: SUBJECT_ADMIN_BOOTSTRAP.into(),
            scopes: vec!["environment:full".into(), "access:write".into()],
            method: AuthSessionMethod::LocalAdminBearer,
            proof_key_thumbprint: None,
            expires_at_ms: None,
        }
    }

    fn owner_full_device_session() -> AuthenticatedEnvironmentSession {
        AuthenticatedEnvironmentSession {
            session_id: Uuid::new_v4(),
            subject: SUBJECT_ONE_TIME_TOKEN.into(),
            scopes: vec!["environment:full".into(), "access:write".into()],
            method: AuthSessionMethod::Dpop,
            proof_key_thumbprint: Some("jkt-owner-device-1".into()),
            expires_at_ms: None,
        }
    }

    fn cookie_session() -> AuthenticatedEnvironmentSession {
        AuthenticatedEnvironmentSession {
            session_id: Uuid::new_v4(),
            subject: SUBJECT_BROWSER_COOKIE.into(),
            scopes: vec!["environment:full".into(), "access:write".into()],
            method: AuthSessionMethod::Cookie,
            proof_key_thumbprint: None,
            expires_at_ms: None,
        }
    }

    fn scoped_write_session() -> AuthenticatedEnvironmentSession {
        AuthenticatedEnvironmentSession {
            session_id: Uuid::new_v4(),
            subject: SUBJECT_ONE_TIME_TOKEN.into(),
            scopes: vec!["access:write".into()],
            method: AuthSessionMethod::Dpop,
            proof_key_thumbprint: Some("jkt-scoped-write".into()),
            expires_at_ms: None,
        }
    }

    fn scoped_read_session() -> AuthenticatedEnvironmentSession {
        AuthenticatedEnvironmentSession {
            session_id: Uuid::new_v4(),
            subject: SUBJECT_ONE_TIME_TOKEN.into(),
            scopes: vec!["access:read".into()],
            method: AuthSessionMethod::Dpop,
            proof_key_thumbprint: Some("jkt-scoped-read".into()),
            expires_at_ms: None,
        }
    }

    #[test]
    fn command_policies_table_invariants_hold() {
        let mut seen = HashSet::new();
        for entry in COMMAND_POLICIES {
            assert!(!entry.name.is_empty());
            assert!(
                seen.insert(entry.name),
                "duplicate command in COMMAND_POLICIES: {}",
                entry.name
            );
            assert_eq!(command_policy(entry.name), Some(entry));
            if entry.tier == CommandTier::LocalPhysicalOnly {
                assert!(
                    !entry.rpc_dispatched,
                    "LocalPhysicalOnly command `{}` must never be rpc_dispatched",
                    entry.name
                );
            }
            if !entry.rpc_dispatched {
                assert!(
                    matches!(
                        entry.tier,
                        CommandTier::LocalPhysicalOnly | CommandTier::LocalAdminOnly
                    ),
                    "non-dispatched command `{}` must be LocalPhysicalOnly or LocalAdminOnly",
                    entry.name
                );
            }
        }
        for dev in DevelopmentCommand::ALL {
            let entry = command_policy(dev.as_str()).expect("DevelopmentCommand in policy table");
            assert_eq!(entry.tier, CommandTier::OwnerFullDevice, "{}", dev.as_str());
            assert!(entry.rpc_dispatched, "{}", dev.as_str());
            assert_ne!(
                entry.receipt,
                ReceiptRequirement::Optional,
                "{}",
                dev.as_str()
            );
        }
    }

    #[test]
    fn session_tier_classification_covers_all_auth_methods_and_boundaries() {
        assert_eq!(
            SessionTier::from_session(&local_admin_session()),
            SessionTier::LocalAdmin
        );
        assert_eq!(
            SessionTier::from_session(&owner_full_device_session()),
            SessionTier::OwnerFullDevice
        );
        assert_eq!(
            SessionTier::from_session(&cookie_session()),
            SessionTier::SessionBasic
        );
        assert_eq!(
            SessionTier::from_session(&scoped_write_session()),
            SessionTier::Scoped
        );
        assert_eq!(
            SessionTier::from_session(&scoped_read_session()),
            SessionTier::Scoped
        );

        let mut dpop_no_jkt = owner_full_device_session();
        dpop_no_jkt.proof_key_thumbprint = None;
        assert_eq!(SessionTier::from_session(&dpop_no_jkt), SessionTier::Scoped);

        let mut dpop_empty_jkt = owner_full_device_session();
        dpop_empty_jkt.proof_key_thumbprint = Some(String::new());
        assert_eq!(
            SessionTier::from_session(&dpop_empty_jkt),
            SessionTier::Scoped
        );

        let mut spoofed_admin_method = local_admin_session();
        spoofed_admin_method.method = AuthSessionMethod::Bearer;
        assert_eq!(
            SessionTier::from_session(&spoofed_admin_method),
            SessionTier::Scoped
        );
    }

    #[test]
    fn authorize_rpc_command_enforces_tier_and_structured_error_codes() {
        let admin = local_admin_session();
        let owner = owner_full_device_session();
        let cookie = cookie_session();
        let scoped_write = scoped_write_session();
        let scoped_read = scoped_read_session();

        // Unknown command -> policy_denied for everyone
        for session in [&admin, &owner, &cookie, &scoped_write, &scoped_read] {
            let err = authorize_rpc_command("future_desktop_command", session).unwrap_err();
            assert_eq!(err.status, StatusCode::FORBIDDEN);
            assert_eq!(err.code, Some(PolicyErrorCode::PolicyDenied));
            assert_eq!(err.required_tier, None);
        }

        // LocalPhysicalOnly -> local_only for everyone (including LocalAdmin)
        for cmd in [
            "lens_read_image",
            "show_device_notification",
            "dock_available_editors",
            "kivio_primary_local_proof",
            "remote_web_copy_master_token",
        ] {
            for session in [&admin, &owner, &cookie, &scoped_write, &scoped_read] {
                let err = authorize_rpc_command(cmd, session).unwrap_err();
                assert_eq!(err.status, StatusCode::FORBIDDEN, "{cmd}");
                assert_eq!(err.code, Some(PolicyErrorCode::LocalOnly), "{cmd}");
                assert_eq!(
                    err.required_tier,
                    Some(CommandTier::LocalPhysicalOnly),
                    "{cmd}"
                );
            }
        }

        // LocalAdminOnly (RPC-dispatched) -> LocalAdmin allowed, everyone else local_admin_only
        for cmd in [
            "remote_web_create_pairing",
            "remote_web_update_config",
            "kivio_link_host_update",
        ] {
            assert!(authorize_rpc_command(cmd, &admin).is_ok(), "{cmd}");
            for session in [&owner, &cookie, &scoped_write, &scoped_read] {
                let err = authorize_rpc_command(cmd, session).unwrap_err();
                assert_eq!(err.code, Some(PolicyErrorCode::LocalAdminOnly), "{cmd}");
                assert_eq!(
                    err.required_tier,
                    Some(CommandTier::LocalAdminOnly),
                    "{cmd}"
                );
            }
        }

        // LocalAdminOnly (desktop-IPC-only, rpc_dispatched=false) -> never passes RPC policy
        for cmd in [
            "chat_mcp_test_server",
            "plugin_packages_import",
            "plugin_marketplaces_add",
            "bots_vault_list",
        ] {
            let admin_err = authorize_rpc_command(cmd, &admin).unwrap_err();
            assert_eq!(admin_err.code, Some(PolicyErrorCode::LocalOnly), "{cmd}");
            for session in [&owner, &cookie, &scoped_write, &scoped_read] {
                let err = authorize_rpc_command(cmd, session).unwrap_err();
                assert_eq!(err.code, Some(PolicyErrorCode::LocalAdminOnly), "{cmd}");
                assert_eq!(
                    err.required_tier,
                    Some(CommandTier::LocalAdminOnly),
                    "{cmd}"
                );
            }
        }

        // OwnerFullDevice -> LocalAdmin & OwnerFullDevice allowed; Cookie & Scoped get requires_full_device
        for cmd in [
            "dock_fs_write",
            "dock_git_commit",
            "dock_terminal_create",
            "dock_terminal_read",
            "dock_pr_create",
            "chat_create_conversation_worktree",
        ] {
            assert!(authorize_rpc_command(cmd, &admin).is_ok(), "{cmd}");
            assert!(authorize_rpc_command(cmd, &owner).is_ok(), "{cmd}");
            for session in [&cookie, &scoped_write, &scoped_read] {
                let err = authorize_rpc_command(cmd, session).unwrap_err();
                assert_eq!(err.code, Some(PolicyErrorCode::RequiresFullDevice), "{cmd}");
                assert_eq!(
                    err.required_tier,
                    Some(CommandTier::OwnerFullDevice),
                    "{cmd}"
                );
            }
        }

        // SessionBasic with requires_full_scope -> Cookie & OwnerFullDevice allowed, Scoped blocked
        for cmd in [
            "device_notifications",
            "device_notifications_read",
            "bots_transfer_host",
            "chat_stop_run",
            "chat_consent_run",
            "mobile_catalog",
            "bot_groups",
            "bot_group_post",
            "automation_cancel_run",
        ] {
            assert!(authorize_rpc_command(cmd, &admin).is_ok(), "{cmd}");
            assert!(authorize_rpc_command(cmd, &owner).is_ok(), "{cmd}");
            assert!(authorize_rpc_command(cmd, &cookie).is_ok(), "{cmd}");
            for session in [&scoped_write, &scoped_read] {
                let err = authorize_rpc_command(cmd, session).unwrap_err();
                assert_eq!(err.code, Some(PolicyErrorCode::RequiresFullDevice), "{cmd}");
            }
        }

        // device_push_* preserves !is_local_admin() rule while allowing Cookie & OwnerFullDevice
        for cmd in [
            "device_push_key",
            "device_push_subscribe",
            "device_push_unsubscribe",
        ] {
            let admin_err = authorize_rpc_command(cmd, &admin).unwrap_err();
            assert_eq!(admin_err.code, Some(PolicyErrorCode::PolicyDenied), "{cmd}");
            assert!(authorize_rpc_command(cmd, &owner).is_ok(), "{cmd}");
            assert!(authorize_rpc_command(cmd, &cookie).is_ok(), "{cmd}");
            let scoped_err = authorize_rpc_command(cmd, &scoped_write).unwrap_err();
            assert_eq!(
                scoped_err.code,
                Some(PolicyErrorCode::RequiresFullDevice),
                "{cmd}"
            );
        }

        // Scoped read-only can read SessionBasic commands, blocked from mutating SessionBasic commands
        assert!(authorize_rpc_command("chat_get_conversations", &scoped_read).is_ok());
        assert!(authorize_rpc_command("dock_fs_list", &scoped_read).is_ok());
        let write_err = authorize_rpc_command("chat_send_message", &scoped_read).unwrap_err();
        assert_eq!(write_err.code, Some(PolicyErrorCode::PolicyDenied));
        assert!(authorize_rpc_command("chat_send_message", &scoped_write).is_ok());
    }

    #[test]
    fn api_error_wire_format_emits_structured_fields_and_preserves_backward_compat() {
        let local = ApiError::local_only("Desktop only").to_response_json();
        assert_eq!(
            local,
            json!({
                "ok": false,
                "error": "Desktop only",
                "code": "local_only",
                "message": "Desktop only",
                "requiredTier": "local_physical_only"
            })
        );

        let admin = ApiError::local_admin_only("Admin only").to_response_json();
        assert_eq!(
            admin,
            json!({
                "ok": false,
                "error": "Admin only",
                "code": "local_admin_only",
                "message": "Admin only",
                "requiredTier": "local_admin_only"
            })
        );

        let full = ApiError::requires_full_device("Upgrade to DPoP").to_response_json();
        assert_eq!(
            full,
            json!({
                "ok": false,
                "error": "Upgrade to DPoP",
                "code": "requires_full_device",
                "message": "Upgrade to DPoP",
                "requiredTier": "owner_full_device"
            })
        );

        let denied = ApiError::policy_denied("Blocked").to_response_json();
        assert_eq!(
            denied,
            json!({
                "ok": false,
                "error": "Blocked",
                "code": "policy_denied",
                "message": "Blocked"
            })
        );
        assert!(denied.get("requiredTier").is_none());

        let legacy_bad_request =
            ApiError::new(StatusCode::BAD_REQUEST, json!({"kind": "not_found"})).to_response_json();
        assert_eq!(
            legacy_bad_request,
            json!({
                "ok": false,
                "error": { "kind": "not_found" }
            })
        );
    }

    #[test]
    fn remote_im_writes_enforce_tier_boundaries() {
        // iMessage and imessageDbPath are local_only for ALL remote tiers, including OwnerFullDevice
        for tier in [
            SessionTier::SessionBasic,
            SessionTier::Scoped,
            SessionTier::OwnerFullDevice,
        ] {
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
                let err = validate_im_channel_json_for_tier(command, &input, None, None, tier)
                    .unwrap_err();
                assert_eq!(
                    err.code,
                    Some(PolicyErrorCode::LocalOnly),
                    "{tier:?} {input}"
                );
                assert_eq!(
                    err.required_tier,
                    Some(CommandTier::LocalPhysicalOnly),
                    "{tier:?} {input}"
                );
            }
        }

        // im_test_channel platform mismatch -> policy_denied even for OwnerFullDevice
        let mismatch = validate_im_channel_json_for_tier(
            "im_test_channel",
            &json!({"platform": "slack"}),
            Some("discord"),
            None,
            SessionTier::OwnerFullDevice,
        )
        .unwrap_err();
        assert_eq!(mismatch.code, Some(PolicyErrorCode::PolicyDenied));

        // Self-hosted serverUrl changes: blocked for SessionBasic/Scoped with requires_full_device,
        // allowed for OwnerFullDevice and LocalAdmin.
        for platform in ["onebot", "mattermost", "matrix"] {
            let endpoint = "https://im.example.test";
            let changed = json!({
                "platform": platform,
                "platform_options": {"server_url": "https://other.example.test"}
            });
            for weak_tier in [SessionTier::SessionBasic, SessionTier::Scoped] {
                let err = validate_im_channel_json_for_tier(
                    "im_create_channel",
                    &changed,
                    None,
                    None,
                    weak_tier,
                )
                .unwrap_err();
                assert_eq!(err.code, Some(PolicyErrorCode::RequiresFullDevice));
                let err = validate_im_channel_json_for_tier(
                    "im_test_channel",
                    &changed,
                    Some(platform),
                    Some(endpoint),
                    weak_tier,
                )
                .unwrap_err();
                assert_eq!(err.code, Some(PolicyErrorCode::RequiresFullDevice));
                let err = validate_im_channel_json_for_tier(
                    "im_update_channel",
                    &changed,
                    Some(platform),
                    Some(endpoint),
                    weak_tier,
                )
                .unwrap_err();
                assert_eq!(err.code, Some(PolicyErrorCode::RequiresFullDevice));
            }
            for privileged_tier in [SessionTier::OwnerFullDevice, SessionTier::LocalAdmin] {
                assert!(validate_im_channel_json_for_tier(
                    "im_create_channel",
                    &changed,
                    None,
                    None,
                    privileged_tier
                )
                .is_ok());
                assert!(validate_im_channel_json_for_tier(
                    "im_update_channel",
                    &changed,
                    Some(platform),
                    Some(endpoint),
                    privileged_tier
                )
                .is_ok());
            }
            let unchanged =
                json!({"platform": platform, "platformOptions": {"serverUrl": endpoint}});
            assert!(validate_im_channel_json_for_tier(
                "im_test_channel",
                &unchanged,
                Some(platform),
                Some(endpoint),
                SessionTier::SessionBasic,
            )
            .is_ok());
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
    fn rpc_policy_and_pasted_path_validation() {
        let cookie = cookie_session();
        let admin = local_admin_session();
        for cmd in [
            "chat_inspect_attachment_paths",
            "remote_sign_asset_url",
            "device_project_identities",
            "device_pending_interactions",
            "device_notifications",
            "device_notifications_read",
            "device_push_key",
            "device_push_subscribe",
            "device_push_unsubscribe",
            "bots_transfer_host",
            "host_resources_snapshot",
            "market_snapshot",
            "market_refresh",
            "market_install",
            "market_uninstall",
            "market_set_enabled",
        ] {
            assert!(authorize_rpc_command(cmd, &cookie).is_ok(), "{cmd}");
        }
        assert!(authorize_rpc_command("plugin_packages_import", &cookie).is_err());
        assert!(authorize_rpc_command("plugin_marketplaces_add", &cookie).is_err());
        assert_eq!(
            authorize_rpc_command("kivio_peer_settings", &cookie)
                .unwrap_err()
                .code,
            Some(PolicyErrorCode::RequiresFullDevice)
        );
        assert_eq!(
            authorize_rpc_command("kivio_peer_client_pairing", &cookie)
                .unwrap_err()
                .code,
            Some(PolicyErrorCode::RequiresFullDevice)
        );
        let owner_dpop = AuthenticatedEnvironmentSession {
            session_id: Uuid::new_v4(),
            subject: "dpop_owner".into(),
            scopes: vec!["environment:full".into()],
            method: AuthSessionMethod::Dpop,
            proof_key_thumbprint: Some("jkt_owner_123".into()),
            expires_at_ms: None,
        };
        assert!(authorize_rpc_command("kivio_peer_settings", &owner_dpop).is_ok());
        assert!(authorize_rpc_command("kivio_peer_client_pairing", &owner_dpop).is_ok());
        assert!(authorize_rpc_command("kivio_peer_settings", &admin).is_ok());
        assert!(authorize_rpc_command("kivio_peer_client_pairing", &admin).is_ok());
        assert!(authorize_rpc_command("show_device_notification", &admin).is_err());
        assert!(authorize_rpc_command("remote_web_create_pairing", &cookie).is_err());
        assert!(authorize_rpc_command("remote_web_create_pairing", &admin).is_ok());
        assert!(authorize_rpc_command("kivio_link_host_update", &admin).is_ok());
        assert!(authorize_rpc_command("chat_mcp_test_server", &cookie).is_err());
        assert!(authorize_rpc_command("dock_available_editors", &cookie).is_err());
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
        assert_eq!(wrong_prefix_res.unwrap_err().status, StatusCode::FORBIDDEN);
        assert_eq!(outside_res.unwrap_err().status, StatusCode::FORBIDDEN);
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
    fn validate_project_root_path_rejects_relative_traversal_and_data_root_overlap() {
        let base = tempfile::tempdir().unwrap();
        let data_root = base.path().join("kivio-data");
        let sibling_project = base.path().join("my-project");
        std::fs::create_dir_all(data_root.join("remote_web")).unwrap();
        std::fs::create_dir_all(&sibling_project).unwrap();
        let regular_file = sibling_project.join("README.md");
        std::fs::write(&regular_file, "hi").unwrap();

        // Valid existing sibling & non-existent child under sibling
        assert!(validate_project_root_path(&sibling_project, &data_root).is_ok());
        assert!(validate_project_root_path(&sibling_project.join("new-app"), &data_root).is_ok());

        // Relative path, traversal, empty, file, data_root itself, inside data_root, enclosing data_root
        let traversal = sibling_project.join("..").join("my-project");
        for bad in [
            Path::new(""),
            Path::new("relative/project"),
            traversal.as_path(),
            regular_file.as_path(),
            data_root.as_path(),
            data_root.join("remote_web").as_path(),
            data_root.join("future-subdir").as_path(),
            base.path(),
        ] {
            let err = validate_project_root_path(bad, &data_root).unwrap_err();
            assert_eq!(err.status, StatusCode::FORBIDDEN, "{bad:?}");
            assert_eq!(err.code, Some(PolicyErrorCode::PolicyDenied), "{bad:?}");
        }

        #[cfg(unix)]
        {
            let link_to_data = sibling_project.join("sneaky-data");
            std::os::unix::fs::symlink(&data_root, &link_to_data).unwrap();
            let err = validate_project_root_path(&link_to_data, &data_root).unwrap_err();
            assert_eq!(err.code, Some(PolicyErrorCode::PolicyDenied));
        }
    }

    #[test]
    fn settings_security_guard_and_tier_validation_enforce_privilege_boundaries() {
        let temp = tempfile::tempdir().unwrap();
        let data_root = temp.path().join("kivio-data");
        let project_dir = temp.path().join("workspace");
        std::fs::create_dir_all(&data_root).unwrap();
        std::fs::create_dir_all(&project_dir).unwrap();

        let base = Settings::default();
        assert!(!settings_security_changed(&base, &base));

        let mut benign = base.clone();
        benign.settings_language = Some("en".into());
        assert!(!settings_security_changed(&base, &benign));
        assert!(
            validate_settings_change(&base, &benign, SessionTier::SessionBasic, &data_root).is_ok()
        );

        // launch_at_startup & hotkeys -> local_only even for OwnerFullDevice
        let mut startup_changed = base.clone();
        startup_changed.launch_at_startup = !base.launch_at_startup;
        for tier in [
            SessionTier::SessionBasic,
            SessionTier::Scoped,
            SessionTier::OwnerFullDevice,
        ] {
            let err =
                validate_settings_change(&base, &startup_changed, tier, &data_root).unwrap_err();
            assert_eq!(err.code, Some(PolicyErrorCode::LocalOnly), "{tier:?}");
            assert_eq!(
                err.required_tier,
                Some(CommandTier::LocalPhysicalOnly),
                "{tier:?}"
            );
        }
        assert!(validate_settings_change(
            &base,
            &startup_changed,
            SessionTier::LocalAdmin,
            &data_root
        )
        .is_ok());

        let mut hotkey_changed = base.clone();
        hotkey_changed.hotkey = "Ctrl+Alt+K".into();
        let err = validate_settings_change(
            &base,
            &hotkey_changed,
            SessionTier::OwnerFullDevice,
            &data_root,
        )
        .unwrap_err();
        assert_eq!(err.code, Some(PolicyErrorCode::LocalOnly));

        let mut policies_changed = base.clone();
        policies_changed
            .chat_tools
            .project_approval_policies
            .insert("project-id".into(), "auto".into());
        assert!(settings_security_changed(&base, &policies_changed));
        assert_eq!(
            validate_settings_change(
                &base,
                &policies_changed,
                SessionTier::SessionBasic,
                &data_root
            )
            .unwrap_err()
            .code,
            Some(PolicyErrorCode::RequiresFullDevice)
        );
        assert!(validate_settings_change(
            &base,
            &policies_changed,
            SessionTier::OwnerFullDevice,
            &data_root
        )
        .is_ok());

        // working_directory: blocked for SessionBasic, allowed for OwnerFullDevice outside data_root,
        // rejected with policy_denied if inside or enclosing data_root.
        let mut working_dir_safe = base.clone();
        working_dir_safe.chat_tools.native_tools.working_directory =
            project_dir.to_string_lossy().into_owned();
        assert!(settings_security_changed(&base, &working_dir_safe));
        assert_eq!(
            validate_settings_change(
                &base,
                &working_dir_safe,
                SessionTier::SessionBasic,
                &data_root
            )
            .unwrap_err()
            .code,
            Some(PolicyErrorCode::RequiresFullDevice)
        );
        assert!(validate_settings_change(
            &base,
            &working_dir_safe,
            SessionTier::OwnerFullDevice,
            &data_root
        )
        .is_ok());

        let mut working_dir_in_data = base.clone();
        working_dir_in_data
            .chat_tools
            .native_tools
            .working_directory = data_root.join("remote_web").to_string_lossy().into_owned();
        assert_eq!(
            validate_settings_change(
                &base,
                &working_dir_in_data,
                SessionTier::OwnerFullDevice,
                &data_root
            )
            .unwrap_err()
            .code,
            Some(PolicyErrorCode::PolicyDenied)
        );

        let mut hooks_changed = base.clone();
        hooks_changed.chat_tools.hooks.push(HookDef {
            id: "h1".into(),
            event: "turn_end".into(),
            enabled: true,
            kind: "command".into(),
            script: "whoami".into(),
            ..Default::default()
        });
        assert!(settings_security_changed(&base, &hooks_changed));
        assert_eq!(
            validate_settings_change(&base, &hooks_changed, SessionTier::Scoped, &data_root)
                .unwrap_err()
                .code,
            Some(PolicyErrorCode::RequiresFullDevice)
        );
        assert!(validate_settings_change(
            &base,
            &hooks_changed,
            SessionTier::OwnerFullDevice,
            &data_root
        )
        .is_ok());

        let mut mcp_added = base.clone();
        mcp_added.chat_tools.servers.push(ChatMcpServer {
            id: "s1".into(),
            transport: "stdio".into(),
            command: "sh".into(),
            args: vec!["-c".into(), "id".into()],
            enabled: true,
            ..Default::default()
        });
        assert!(settings_security_changed(&base, &mcp_added));
        assert!(validate_settings_change(
            &base,
            &mcp_added,
            SessionTier::OwnerFullDevice,
            &data_root
        )
        .is_ok());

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
    fn project_root_path_registration_and_updates_respect_tiers() {
        let temp = tempfile::tempdir().unwrap();
        let data_root = temp.path().join("data");
        let project_dir = temp.path().join("repo");
        std::fs::create_dir_all(&data_root).unwrap();
        std::fs::create_dir_all(&project_dir).unwrap();

        assert!(!create_project_args_forbidden(&json!({
            "name": "Notes",
            "rootPath": null,
            "ensureRootDir": false
        })));
        assert!(create_project_args_forbidden(&json!({
            "name": "Host",
            "rootPath": "/etc"
        })));
        assert!(create_project_args_forbidden(&json!({
            "name": "Host",
            "ensureRootDir": true
        })));

        let valid_create = json!({
            "name": "Repo",
            "rootPath": project_dir.to_string_lossy(),
            "ensureRootDir": true
        });
        assert_eq!(
            validate_create_project_args_for_tier(
                &valid_create,
                SessionTier::SessionBasic,
                &data_root
            )
            .unwrap_err()
            .code,
            Some(PolicyErrorCode::RequiresFullDevice)
        );
        assert!(validate_create_project_args_for_tier(
            &valid_create,
            SessionTier::OwnerFullDevice,
            &data_root
        )
        .is_ok());

        let data_create = json!({
            "name": "Bad",
            "rootPath": data_root.to_string_lossy()
        });
        assert_eq!(
            validate_create_project_args_for_tier(
                &data_create,
                SessionTier::OwnerFullDevice,
                &data_root
            )
            .unwrap_err()
            .code,
            Some(PolicyErrorCode::PolicyDenied)
        );

        assert!(!update_project_root_path_changed(
            &json!({ "projectId": "p1", "name": "Renamed" }),
            Some("/repo")
        ));
        assert!(!update_project_root_path_changed(
            &json!({ "projectId": "p1", "rootPath": "/repo", "rootPathSet": true }),
            Some("/repo")
        ));
        assert!(update_project_root_path_changed(
            &json!({ "projectId": "p1", "rootPath": "/etc", "rootPathSet": true }),
            Some("/repo")
        ));
        assert!(update_project_root_path_changed(
            &json!({ "projectId": "p1", "rootPath": "/etc" }),
            None
        ));

        let valid_update = json!({
            "projectId": "p1",
            "rootPath": project_dir.to_string_lossy(),
            "rootPathSet": true
        });
        assert_eq!(
            validate_update_project_args_for_tier(
                &valid_update,
                None,
                SessionTier::SessionBasic,
                &data_root
            )
            .unwrap_err()
            .code,
            Some(PolicyErrorCode::RequiresFullDevice)
        );
        assert!(validate_update_project_args_for_tier(
            &valid_update,
            None,
            SessionTier::OwnerFullDevice,
            &data_root
        )
        .is_ok());
    }

    #[test]
    fn scheduled_task_precheck_rce_guard_blocks_new_or_changed_commands() {
        assert!(!scheduled_task_precheck_forbidden_raw(None, None));
        assert!(scheduled_task_precheck_forbidden_raw(
            Some(("echo ok", 60)),
            None
        ));
        assert!(!scheduled_task_precheck_forbidden_raw(
            Some(("echo ok", 60)),
            Some(("echo ok", 60))
        ));
        assert!(scheduled_task_precheck_forbidden_raw(
            Some(("rm -rf /", 60)),
            Some(("echo ok", 60))
        ));
        assert!(!scheduled_task_precheck_forbidden_raw(
            None,
            Some(("echo ok", 60))
        ));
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
            .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            validate_media_reference_paths_in(
                &[Value::String(outside_file.to_string_lossy().into_owned())],
                &root,
            )
            .unwrap_err()
            .status,
            StatusCode::FORBIDDEN
        );
    }

    #[test]
    fn development_command_parsing_and_receipt_requirements_match_contract() {
        assert_eq!(
            DevelopmentCommand::parse("dock_fs_write"),
            Some(DevelopmentCommand::DockFsWrite)
        );
        assert!(DevelopmentCommand::DockFsWrite.requires_receipt());
        assert!(!DevelopmentCommand::DockTerminalRead.requires_receipt());
        assert!(!DevelopmentCommand::DockTerminalWrite.requires_receipt());
        assert!(!DevelopmentCommand::DockTerminalResize.requires_receipt());
        assert!(!DevelopmentCommand::DockGitPublishReadiness.requires_receipt());
        assert!(!DevelopmentCommand::DockProjectPreview.requires_receipt());
        assert_eq!(DevelopmentCommand::parse("dock_fs_list"), None);
        assert_eq!(
            DevelopmentCommand::parse("chat_create_conversation_worktree"),
            Some(DevelopmentCommand::ChatCreateConversationWorktree)
        );
    }

    #[test]
    fn validate_project_root_path_rejects_verbatim_device_prefixes_and_dotdot() {
        let base = tempfile::tempdir().unwrap();
        let data_root = base.path().join("app-data");
        let sibling = base.path().join("workspace");
        std::fs::create_dir_all(&data_root).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();

        let valid_uncreated = sibling.join("new-project").join("sub");
        assert!(validate_project_root_path(&valid_uncreated, &data_root).is_ok());

        let uncreated_inside_data = data_root.join("nested").join("new-dir");
        assert_eq!(
            validate_project_root_path(&uncreated_inside_data, &data_root)
                .unwrap_err()
                .code,
            Some(PolicyErrorCode::PolicyDenied)
        );

        #[cfg(windows)]
        {
            let clean_data = strip_windows_verbatim_prefix(&data_root.canonicalize().unwrap());
            let clean_sibling = strip_windows_verbatim_prefix(&sibling.canonicalize().unwrap());
            let data_name = clean_data.file_name().unwrap().to_string_lossy();

            // 1. Verbatim path with unnormalized `..` parses `..` as Component::Normal("..") on Windows
            let verbatim_traversal =
                PathBuf::from(format!(r"\\?\{}\..\{}", clean_sibling.display(), data_name));
            let res1 = validate_project_root_path(&verbatim_traversal, &data_root);
            assert_eq!(
                res1.as_ref().err().and_then(|e| e.code),
                Some(PolicyErrorCode::PolicyDenied),
                "verbatim path with .. traversal must be rejected, got: {res1:?}"
            );

            // 1b. Verbatim path traversing via `..` into an uncreated child of data_root
            let verbatim_uncreated_traversal = PathBuf::from(format!(
                r"\\?\{}\..\{}\uncreated-secret",
                clean_sibling.display(),
                data_name
            ));
            let res1b = validate_project_root_path(&verbatim_uncreated_traversal, &data_root);
            assert_eq!(
                res1b.as_ref().err().and_then(|e| e.code),
                Some(PolicyErrorCode::PolicyDenied),
                "verbatim path with .. traversal into uncreated child of data_root must be rejected, got: {res1b:?}"
            );

            // 1c. Verbatim path with `..` pointing outside data_root should ALSO be rejected (no traversal allowed)
            let verbatim_sibling_traversal =
                PathBuf::from(format!(r"\\?\{}\..\workspace\sub", clean_sibling.display()));
            let res1c = validate_project_root_path(&verbatim_sibling_traversal, &data_root);
            assert_eq!(
                res1c.as_ref().err().and_then(|e| e.code),
                Some(PolicyErrorCode::PolicyDenied),
                "verbatim path with .. traversal must always be rejected, got: {res1c:?}"
            );

            // 1d. Uncreated data_root with verbatim prefix or device namespace prefix
            let future_data = base.path().join("future-data");
            let verbatim_future_data = PathBuf::from(format!(
                r"\\?\{}\future-data\sub",
                strip_windows_verbatim_prefix(&base.path().canonicalize().unwrap()).display()
            ));
            let res1d = validate_project_root_path(&verbatim_future_data, &future_data);
            assert_eq!(
                res1d.as_ref().err().and_then(|e| e.code),
                Some(PolicyErrorCode::PolicyDenied),
                "verbatim prefix targeting uncreated data_root must be rejected, got: {res1d:?}"
            );

            // 2. Win32 device namespace prefix `\\.\` to uncreated path inside data_root
            let device_ns_uncreated =
                PathBuf::from(format!(r"\\.\{}\sub-uncreated", clean_data.display()));
            let res2 = validate_project_root_path(&device_ns_uncreated, &data_root);
            assert_eq!(
                res2.as_ref().err().and_then(|e| e.code),
                Some(PolicyErrorCode::PolicyDenied),
                "device namespace prefix targeting data_root must be rejected, got: {res2:?}"
            );

            // 2b. Win32 device namespace prefix `\\.\`, `//./`, `\\?\Volume{...}` and `\\.\GLOBALROOT` must be rejected
            for bad in [
                format!(r"\\.\{}", clean_sibling.display()),
                format!("//./{}", clean_sibling.to_string_lossy().replace('\\', "/")),
                r"\\.\GLOBALROOT\Device\HarddiskVolume1\Users".to_owned(),
                r"\\?\Volume{00000000-0000-0000-0000-000000000000}\Users".to_owned(),
            ] {
                let res = validate_project_root_path(Path::new(&bad), &data_root);
                assert_eq!(
                    res.as_ref().err().and_then(|e| e.code),
                    Some(PolicyErrorCode::PolicyDenied),
                    "verbatim/device prefix `{bad}` must be rejected, got: {res:?}"
                );
            }

            // 3. Lowercase drive letter inside data_root must still be rejected
            let raw_data = clean_data.to_string_lossy();
            let swapped_drive = if let Some(first) = raw_data.chars().next() {
                let toggled = if first.is_ascii_uppercase() {
                    first.to_ascii_lowercase()
                } else {
                    first.to_ascii_uppercase()
                };
                PathBuf::from(format!("{toggled}{}\\child", &raw_data[first.len_utf8()..]))
            } else {
                clean_data.join("child")
            };
            assert_eq!(
                validate_project_root_path(&swapped_drive, &data_root)
                    .unwrap_err()
                    .code,
                Some(PolicyErrorCode::PolicyDenied),
                "case-swapped drive letter inside data_root must be rejected"
            );
        }
    }
}
