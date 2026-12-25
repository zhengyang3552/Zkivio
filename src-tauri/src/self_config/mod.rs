//! Thin adapter bridging `NativeCallCtx` to `kivio-tools::self_config`.

pub use kivio_tools::self_config::{configure_definition, inspect_definition};

use crate::mcp::native_registry::{NativeCallCtx, NativeToolFuture};
use crate::mcp::AppSettingsMcpHost;

pub fn inspect(ctx: NativeCallCtx<'_>) -> NativeToolFuture<'_> {
    Box::pin(async move {
        let host = AppSettingsMcpHost::new(ctx.app.clone());
        let sc = kivio_tools::self_config::SelfConfigContext {
            host: &host,
            workspace: ctx.workspace,
            arguments: ctx.arguments,
            depth: ctx.native_ctx.map(|c| c.depth),
        };
        kivio_tools::self_config::inspect(sc).await
    })
}

pub fn configure(ctx: NativeCallCtx<'_>) -> NativeToolFuture<'_> {
    Box::pin(async move {
        let host = AppSettingsMcpHost::new(ctx.app.clone());
        let sc = kivio_tools::self_config::SelfConfigContext {
            host: &host,
            workspace: ctx.workspace,
            arguments: ctx.arguments,
            depth: ctx.native_ctx.map(|c| c.depth),
        };
        kivio_tools::self_config::configure(sc).await
    })
}
