//! Host-independent model providers, OAuth credential flows, usage ledger & pricing,
//! outbound network proxy, connectors OAuth, web search / fetch adapters, and pure HTTP protocol layer.

pub mod api;
pub mod connectors;
pub mod host;
pub mod model;
pub mod model_metadata;
pub mod network_proxy;
pub mod opencode_free;
pub mod provider_oauth;
pub mod provider_request;
pub mod usage;
pub mod util;
pub mod web_search;

pub use host::{
    install_host, DefaultProviderRuntime, ProviderRuntime, ProvidersHost, StandaloneProvidersHost,
};
