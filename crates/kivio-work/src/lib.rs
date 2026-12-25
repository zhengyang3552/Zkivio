//! Host-independent autonomous work domains for Kivio:
//! - `peer_handoff`: persistent cross-machine peer links, SSE thread relay, client pairing,
//!   and live thread + uncommitted Git workspace handoff.
//! - `scheduled_tasks`: scheduled prompts, OS file watchers, webhook triggers, and run history.
//! - `automation`: node-graph canvas workflows, validation, interpolation, scheduling, runner,
//!   and conversation workflow execution.
//! - `bots`: digital employee store, memory, vault, items, direct messaging, peer delivery,
//!   remote/workbench/paired collaboration, tidy-up, and tools.

pub mod automation;
pub mod bots;
pub mod host;
pub mod peer_handoff;
pub mod scheduled_tasks;
pub mod util;

pub use host::{install_host, StandaloneWorkHost, WorkHost};
