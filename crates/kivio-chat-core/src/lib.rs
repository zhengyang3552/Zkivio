//! Core Tauri-independent chat domain kernels for Kivio:
//! - Chat domain types (`types`)
//! - Storage & repository (`storage`, `repository`)
//! - Session history & SQLite history projection (`session_history`, `history_projection`)
//! - Stream & draft journals (`stream_journal`, `draft_journal`)
//! - Knowledge base indexing, storage & retrieval (`knowledge_base`)
//! - Turn diff capture (`turn_diff`)
//! - Attachments, artifacts & memory (`attachments`, `artifacts`, `memory`)
//! - Ask-user schemas & validation (`ask_user`)
//! - Context measurement & policy pure kernels (`context_measure`, `context_policy`)
//! - Chat protocol state machine (`protocol`)

pub mod artifacts;
pub mod ask_user;
pub mod attachment_refs;
pub mod attachments;
pub mod context_measure;
pub mod context_policy;
pub mod draft_journal;
pub mod history_projection;
pub mod host;
pub mod knowledge_base;
pub mod memory;
pub mod protocol;
pub mod repository;
pub mod session_history;
pub mod storage;
pub mod stream_journal;
pub mod turn_diff;
pub mod types;
pub mod util;

pub use host::{install_host, ChatCoreHost, StandaloneChatCoreHost};
pub use types::*;
