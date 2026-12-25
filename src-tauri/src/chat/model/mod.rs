//! Provider-agnostic Chat model contracts and provider adapters.
//!
//! Pure wire adapters live in `kivio-providers::model`; this thin module bridges
//! `AppState` (`ProviderRuntimeState`, `RequestDebugState`, `UsageLedger`) and
//! keeps the `agent_runtime` adapter for `chat::agent`.

use std::collections::HashSet;

use kivio_providers::host::ProviderRuntime;
use kivio_providers::model::debug::{DebugCaptureArgs, DebugResponseCapture};
use kivio_providers::model::ModelCallContext;
use serde_json::Value;

use crate::chat::provider_runtime::ProviderRuntimeState;
use crate::chat::request_debug::{build_debug_record, DebugRecordArgs, RequestDebugResponse};
use crate::mcp::ChatToolDefinition;
use crate::settings::ModelProvider;
use crate::state::AppState;
use crate::usage::UsageRecordInput;

pub(crate) mod agent_runtime;

pub use kivio_providers::model::types::*;
pub use kivio_providers::model::{
    anthropic, context_usage, extract_status_code, gemini, generate_request_from_model_messages,
    is_missing_stream_terminal_error, is_permanent_provider_error, openai, responses,
    split_workbench_system_suffix, stream_read_error, types, ModelError, ModelErrorKind,
    WORKBENCH_LOCATION_PROMPT_HEAD,
};

impl ProviderRuntime for ProviderRuntimeState {
    fn pick_active_key(
        &self,
        provider_id: &str,
        keys: &[String],
        tried: &HashSet<usize>,
    ) -> Option<usize> {
        ProviderRuntimeState::pick_active_key(self, provider_id, keys, tried)
    }

    fn mark_key_failed(&self, provider_id: &str, key: &str) {
        ProviderRuntimeState::mark_key_failed(self, provider_id, key);
    }

    fn mark_key_ok(&self, provider_id: &str, key: &str) {
        ProviderRuntimeState::mark_key_ok(self, provider_id, key);
    }

    fn prompt_cache_key_unsupported(&self, base_url: &str) -> bool {
        ProviderRuntimeState::prompt_cache_key_unsupported(self, base_url)
    }

    fn mark_prompt_cache_key_unsupported(&self, base_url: &str) {
        ProviderRuntimeState::mark_prompt_cache_key_unsupported(self, base_url);
    }

    fn reasoning_replay_unsupported(&self, base_url: &str, model: &str) -> bool {
        ProviderRuntimeState::reasoning_replay_unsupported(self, base_url, model)
    }

    fn mark_reasoning_replay_unsupported(&self, base_url: &str, model: &str) {
        ProviderRuntimeState::mark_reasoning_replay_unsupported(self, base_url, model);
    }

    fn prompt_cache_retention_unsupported(&self, base_url: &str) -> bool {
        ProviderRuntimeState::prompt_cache_retention_unsupported(self, base_url)
    }

    fn mark_prompt_cache_retention_unsupported(&self, base_url: &str) {
        ProviderRuntimeState::mark_prompt_cache_retention_unsupported(self, base_url);
    }
}

pub(crate) fn record_debug_for(state: &AppState, args: DebugCaptureArgs<'_>) {
    if !state.request_debug_enabled() {
        return;
    }
    let response = match args.response {
        DebugResponseCapture::Output {
            output,
            status_code,
        } => RequestDebugResponse::from_output(output, status_code),
        DebugResponseCapture::Error { error, status_code } => {
            RequestDebugResponse::from_error(error, status_code)
        }
    };
    let record = build_debug_record(DebugRecordArgs {
        provider: args.provider,
        request: args.request,
        label: args.label,
        started_at: args.started_at,
        duration_ms: args.duration_ms,
        status: args.status,
        url: args.url,
        headers: args.headers,
        body: args.body,
        stream: args.stream,
        response,
    });
    state.request_debug().record(record);
}

pub fn generate_request_from_openai_messages(
    model: &str,
    messages: Vec<Value>,
    tools: Option<&[ChatToolDefinition]>,
    options: GenerateOptions,
    label: &str,
    context: GenerateRequestContext,
) -> GenerateRequest {
    kivio_providers::model::generate_request_from_openai_messages(
        model,
        messages,
        tools
            .unwrap_or_default()
            .iter()
            .map(ModelTool::from)
            .collect(),
        options,
        label,
        context,
    )
}

pub(crate) async fn generate_with_chat_provider(
    state: &AppState,
    provider: &ModelProvider,
    retry_attempts: usize,
    request: GenerateRequest,
) -> Result<GenerateOutput, ModelError> {
    let client_for = |p: &ModelProvider| state.client_for(p);
    let record_debug = |args: DebugCaptureArgs<'_>| record_debug_for(state, args);
    let record_usage = |input: UsageRecordInput<'_>| crate::usage::record_model_call(state, input);
    let ctx = ModelCallContext {
        runtime: state.provider_runtime(),
        client_for: &client_for,
        debug_enabled: state.request_debug_enabled(),
        record_debug: &record_debug,
        record_usage: &record_usage,
    };
    kivio_providers::model::generate_with_chat_provider(&ctx, provider, retry_attempts, request)
        .await
}

pub(crate) async fn stream_with_chat_provider(
    state: &AppState,
    provider: &ModelProvider,
    retry_attempts: usize,
    request: GenerateRequest,
    sink: &mut (dyn StreamSink + Send),
) -> Result<GenerateOutput, ModelError> {
    let client_for = |p: &ModelProvider| state.client_for(p);
    let record_debug = |args: DebugCaptureArgs<'_>| record_debug_for(state, args);
    let record_usage = |input: UsageRecordInput<'_>| crate::usage::record_model_call(state, input);
    let ctx = ModelCallContext {
        runtime: state.provider_runtime(),
        client_for: &client_for,
        debug_enabled: state.request_debug_enabled(),
        record_debug: &record_debug,
        record_usage: &record_usage,
    };
    kivio_providers::model::stream_with_chat_provider(&ctx, provider, retry_attempts, request, sink)
        .await
}

pub(crate) async fn generate_via_stream_collect(
    state: &AppState,
    provider: &ModelProvider,
    retry_attempts: usize,
    request: GenerateRequest,
) -> Result<GenerateOutput, ModelError> {
    let mut sink = |_: StreamPart| Ok(());
    stream_with_chat_provider(state, provider, retry_attempts, request, &mut sink).await
}
