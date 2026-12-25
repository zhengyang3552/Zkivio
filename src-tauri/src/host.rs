//! Host services and event delivery. The server never needs a GUI handle.
pub(crate) mod lifecycle;
mod runtime;
pub use runtime::*;
