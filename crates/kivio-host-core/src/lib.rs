//! State that lives with an execution host, independent of any window, IPC or GUI runtime.

pub mod app_identity;
pub mod chat_protocol;
pub mod chat_types;
pub mod context;
pub mod hooks;
pub mod lsp;
pub mod model_database;
pub mod network_proxy;
pub mod oauth;
pub mod ownership;
pub mod route_contract;
pub mod settings;
pub mod shell;
pub mod sqlite;
pub mod storage;
pub mod turns;

pub use app_identity::{
    app_data_dir, is_dev_channel, oauth_service, product_name, set_app_data_dir_override,
    user_home_dir, user_home_name, APP_IDENTIFIER, APP_VERSION,
};

#[cfg(test)]
mod build_channel;
