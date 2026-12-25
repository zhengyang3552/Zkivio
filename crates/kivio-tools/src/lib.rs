//! Host-independent tool runtimes, MCP client & connection manager, plugin packages,
//! skills discovery & installation, marketplace catalogs, self-configuration, PATH enrichment,
//! and subprocess console-suppression helpers for Kivio.

pub mod host;
pub mod market;
pub mod mcp;
pub mod native_tools;
pub mod path_env;
pub mod plugins;
pub mod proc;
pub mod self_config;
pub mod skills;

pub use host::{
    install_host, McpEventSink, NativeToolMeta, SecretRedactor, SettingsMcpHost, ShellToolRuntime,
    StandaloneToolsHost, ToolsHost,
};
