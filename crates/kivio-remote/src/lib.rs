//! Remote Web HTTP/WS gateway, DPoP/Cookie auth, receipts, Web Push, embedded frontend assets,
//! and the Kivio Link multi-device protocol/tunnel/discovery engine — completely decoupled from Tauri.

pub const KIVIO_APP_VERSION: &str = env!("KIVIO_APP_VERSION");

pub mod embed;
pub mod kivio_link;
pub mod network;
pub mod remote_web;
