//! Host IPC command adapters for the IM Gateway.

use crate::host::{AppHandle, State};

use super::types::{
    ImChannelCreateInput, ImChannelSecrets, ImChannelSummary, ImChannelUpdateInput, ImPlatform,
    ImPlatformOptions, ImQrPollResult, ImQrStartResult, ImSnapshot, ImTestResult,
};
use super::{host_arc, HostImBotHost, ImGateway};

pub fn im_snapshot(app: AppHandle, gateway: State<'_, ImGateway>) -> Result<ImSnapshot, String> {
    let host = HostImBotHost::new(app);
    gateway.snapshot(&host)
}

pub fn im_create_channel(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    input: ImChannelCreateInput,
) -> Result<ImChannelSummary, String> {
    gateway.create_channel(&host_arc(&app), input)
}

pub fn im_update_channel(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    id: String,
    patch: ImChannelUpdateInput,
) -> Result<ImChannelSummary, String> {
    gateway.update_channel(&host_arc(&app), &id, patch)
}

pub fn im_delete_channel(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    id: String,
) -> Result<(), String> {
    let host = HostImBotHost::new(app);
    gateway.delete_channel(&host, &id)
}

pub fn im_reconnect_channel(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    id: String,
) -> Result<ImSnapshot, String> {
    gateway.reconnect_channel(&host_arc(&app), &id)
}

pub async fn im_test_channel(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    channel_id: Option<String>,
    platform: ImPlatform,
    secrets: Option<ImChannelSecrets>,
    platform_options: Option<ImPlatformOptions>,
) -> Result<ImTestResult, String> {
    let host = HostImBotHost::new(app);
    Ok(gateway
        .test_channel(
            &host,
            channel_id.as_deref(),
            platform,
            secrets,
            platform_options,
        )
        .await)
}

pub async fn im_approve_pairing(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    code: String,
) -> Result<ImSnapshot, String> {
    let host = HostImBotHost::new(app);
    gateway.approve_pairing(&host, &code).await
}

pub fn im_reject_pairing(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    code: String,
) -> Result<ImSnapshot, String> {
    let host = HostImBotHost::new(app);
    gateway.reject_pairing(&host, &code)
}

pub fn im_remove_allowed_sender(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    channel_id: String,
    sender_id: String,
) -> Result<ImSnapshot, String> {
    let host = HostImBotHost::new(app);
    gateway.remove_allowed_sender(&host, &channel_id, &sender_id)
}

pub async fn im_start_wechat_qr(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    platform_options: Option<ImPlatformOptions>,
) -> Result<ImQrStartResult, String> {
    let host = HostImBotHost::new(app);
    gateway.start_wechat_qr(&host, platform_options).await
}

pub async fn im_poll_wechat_qr(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    session_id: String,
) -> Result<ImQrPollResult, String> {
    let host = HostImBotHost::new(app);
    gateway.poll_wechat_qr(&host, &session_id).await
}

pub async fn im_start_feishu_qr(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    platform_options: Option<ImPlatformOptions>,
) -> Result<ImQrStartResult, String> {
    let host = HostImBotHost::new(app);
    gateway.start_feishu_qr(&host, platform_options).await
}

pub async fn im_poll_feishu_qr(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    session_id: String,
) -> Result<ImQrPollResult, String> {
    let host = HostImBotHost::new(app);
    gateway.poll_feishu_qr(&host, &session_id).await
}

pub async fn im_start_qq_qr(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
) -> Result<ImQrStartResult, String> {
    let host = HostImBotHost::new(app);
    gateway.start_qq_qr(&host).await
}

pub async fn im_poll_qq_qr(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    session_id: String,
) -> Result<ImQrPollResult, String> {
    let host = HostImBotHost::new(app);
    gateway.poll_qq_qr(&host, &session_id).await
}
