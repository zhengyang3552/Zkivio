//! Thin host wrapper over `kivio_chat_core::context_measure`.

use crate::chat::agent::history::RuntimeMessage;
use crate::chat::model::ModelTool;
use crate::chat::types::ContextUsageSegment;
use crate::settings::ModelProvider;

#[cfg(test)]
pub use kivio_chat_core::context_measure::LiveContextMeasurement;
pub use kivio_chat_core::context_measure::{measure_prepared_request_with, resolve_display};

/// Three display groups measured from the request that is about to be sent.
pub(crate) fn measure_prepared_request(
    messages: &[RuntimeMessage],
    tools: &[ModelTool],
    provider: Option<&ModelProvider>,
    model: &str,
) -> Vec<ContextUsageSegment> {
    measure_prepared_request_with(messages, tools, |message| {
        super::context_estimate::runtime_message_image_tokens(message, provider, model)
    })
}
