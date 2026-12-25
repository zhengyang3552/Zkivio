//! HTTP 客户端、provider 凭据解析、retry / failover 与 Lens 流式桥接。
//!
//! 纯 HTTP 客户端构造、重试/故障转移与文本/OCR 调用层位于 `kivio-providers::api`；
//! 本模块保留 `AppState` 薄适配与桌面 Lens 流式事件桥（`call_vision_api` / `stream_chat_call` /
//! `stream_translate_combined` / `LensEventSink` / `CombinedTranslateEventSink`）。

use std::{future::Future, path::Path};

#[cfg(feature = "desktop")]
use tauri::{AppHandle, Emitter, State};

use crate::chat::model::{
    generate_with_chat_provider, GenerateOptions, GenerateRequest, ModelError, ModelErrorKind,
    ModelMessage, ModelRole, RequestMetadata,
};
#[cfg(feature = "desktop")]
use crate::chat::model::{stream_with_chat_provider, StreamPart, StreamSink};
#[cfg(feature = "desktop")]
use crate::lens_commands::resolve_explain_image_path;
#[cfg(feature = "desktop")]
use crate::prompts::COMBINED_TRANSLATE_SEPARATOR;
use crate::settings;
#[cfg(feature = "desktop")]
use crate::settings::{default_lens_system_prompt, no_think_instruction, ExplainMessage};
use crate::state::AppState;

pub use kivio_providers::api::{
    attach_json_body, build_http_client, build_loopback_http_client, direct_http_client,
    effective_retry_attempts, extract_status_code, format_reqwest_error, is_failover_error,
    ocr_image_message, resolve_provider_credentials, send_model_with_failover, send_with_retry,
    shared_http_client, shared_mcp_http_client, with_chat_request_timeout, with_retry_budget,
    with_standard_request_timeout, ProviderConnectionInput, RetryBudget, ThinkingChoice,
    Utf8StreamDecoder, CHAT_COMPLETION_REQUEST_TIMEOUT, RETRY_PROGRESS,
    STANDARD_HTTP_REQUEST_TIMEOUT,
};

pub async fn send_with_failover<F, Fut>(
    state: &AppState,
    label: &str,
    attempts: usize,
    provider_id: &str,
    api_keys: &[String],
    send: F,
) -> Result<reqwest::Response, String>
where
    F: Fn(&str) -> Fut,
    Fut: Future<Output = Result<reqwest::Response, reqwest::Error>>,
{
    kivio_providers::api::send_with_failover(
        state.provider_runtime(),
        label,
        attempts,
        provider_id,
        api_keys,
        send,
    )
    .await
}

fn legacy_request_metadata(
    label: &str,
    usage_source: &str,
    usage_operation: &str,
) -> RequestMetadata {
    RequestMetadata {
        label: label.to_string(),
        usage_source: Some(usage_source.to_string()),
        usage_operation: Some(usage_operation.to_string()),
        ..RequestMetadata::default()
    }
}

/// 纯文本模型调用（翻译器 / 选中文本翻译 / 本地 OCR 后翻译的非流式路径）。
#[allow(clippy::too_many_arguments)]
pub async fn call_openai_text(
    state: &AppState,
    config: &settings::ModelProvider,
    model: &str,
    prompt: String,
    retry_attempts: usize,
    thinking: ThinkingChoice,
    usage_source: &str,
    usage_operation: &str,
) -> Result<String, String> {
    if model.trim().is_empty() {
        return Err("Please select a model first".to_string());
    }
    let request = GenerateRequest {
        model: model.to_string(),
        system: String::new(),
        messages: vec![ModelMessage::text(ModelRole::User, prompt)],
        tools: Vec::new(),
        options: thinking.apply(GenerateOptions::default()),
        metadata: legacy_request_metadata("Text API", usage_source, usage_operation),
    };
    let output = generate_with_chat_provider(state, config, retry_attempts, request)
        .await
        .map_err(|err| err.to_string())?;
    Ok(output.text.trim().to_string())
}

/// 带图的 OCR/视觉调用（截图翻译非流式路径）。
#[allow(clippy::too_many_arguments)]
pub async fn call_openai_ocr(
    state: &AppState,
    config: &settings::ModelProvider,
    model: &str,
    image_path: &Path,
    prompt: &str,
    retry_attempts: usize,
    thinking: ThinkingChoice,
    usage_source: &str,
    usage_operation: &str,
) -> Result<String, String> {
    if model.trim().is_empty() {
        return Err("Please select a model first".to_string());
    }
    let request = GenerateRequest {
        model: model.to_string(),
        system: String::new(),
        messages: vec![ocr_image_message(image_path, prompt)?],
        tools: Vec::new(),
        options: thinking.apply(GenerateOptions::default()),
        metadata: legacy_request_metadata("OCR API", usage_source, usage_operation),
    };
    let output = generate_with_chat_provider(state, config, retry_attempts, request)
        .await
        .map_err(|err| err.to_string())?;
    Ok(output.text.trim().to_string())
}

/// 调用视觉 API（截图解释 / Lens 共用）
/// 支持流式输出：如果 stream 为 true，通过 `LensEventSink` 逐段 emit `event_name` 事件。
/// `provider_id_override` 非空时使用指定 provider/model（用于 lens 选择独立模型）；空则走 explain 配置。
#[allow(clippy::too_many_arguments)]
#[cfg(feature = "desktop")]
pub async fn call_vision_api(
    app: &AppHandle,
    state: &State<'_, AppState>,
    image_id: &str,
    messages: Vec<ExplainMessage>,
    language: &str,
    retry_attempts: usize,
    stream: bool,
    stream_kind: &str,
    event_name: &str,
    provider_id_override: Option<&str>,
    model_override: Option<&str>,
    system_prompt_override: Option<&str>,
    thinking: ThinkingChoice,
    usage_source: &str,
    usage_operation: &str,
) -> Result<String, String> {
    let settings = state.settings_read().clone();
    let provider_id = provider_id_override
        .filter(|s| !s.is_empty())
        .unwrap_or(&settings.translator_provider_id);
    let provider = settings
        .get_provider(provider_id)
        .ok_or_else(|| "Vision provider not found".to_string())?;

    // image_id 为空 → 走纯文本对话路径（不附图）
    let has_image = !image_id.is_empty();

    // 优先用调用方传入的 system_prompt_override；否则用默认模板（区分有/无图片）
    // 关闭思考时在 system 末尾追加显式禁止指令，作为参数层不生效时的兜底
    // （适配器层会按 provider 元数据补 thinking 禁用字段）
    let system_prompt_to_use = {
        let base = match system_prompt_override.filter(|s| !s.is_empty()) {
            Some(s) => s.to_string(),
            None => default_lens_system_prompt(language, has_image),
        };
        if !thinking.enabled {
            format!("{}{}", base, no_think_instruction(language))
        } else {
            base
        }
    };

    let explain_role = |role: &str| -> ModelRole {
        if role == "assistant" {
            ModelRole::Assistant
        } else {
            ModelRole::User
        }
    };
    let mut api_messages: Vec<ModelMessage> = Vec::new();
    if has_image {
        let image_path = resolve_explain_image_path(app, state, image_id)?;
        if let Some(first) = messages.first() {
            api_messages.push(ocr_image_message(&image_path, &first.content)?);
            for message in messages.iter().skip(1) {
                api_messages.push(ModelMessage::text(
                    explain_role(&message.role),
                    message.content.clone(),
                ));
            }
        }
    } else {
        // 纯文本：每条 message 直接 push（无图）
        for message in messages.iter() {
            api_messages.push(ModelMessage::text(
                explain_role(&message.role),
                message.content.clone(),
            ));
        }
    }

    let model = model_override
        .filter(|s| !s.is_empty())
        .unwrap_or(&settings.translator_model);
    if model.trim().is_empty() {
        return Err("Please select a model first".to_string());
    }
    let request = GenerateRequest {
        model: model.to_string(),
        system: system_prompt_to_use,
        messages: api_messages,
        tools: Vec::new(),
        options: thinking.apply(GenerateOptions::default()),
        metadata: legacy_request_metadata("Vision API", usage_source, usage_operation),
    };

    if stream {
        // 启动新流：递增代号，存到本流持有的快照里；sink 每次 emit 只要发现全局代号 != 自己的快照
        // 就返回 Cancelled 错，适配器沿 `?` 上抛回来。
        let generation = state.lens().begin_stream();
        let mut sink = LensEventSink::new(
            |payload| {
                let _ = app.emit(event_name, payload);
            },
            image_id,
            stream_kind,
            state.lens(),
            generation,
        );
        let result =
            stream_with_chat_provider(state.inner(), provider, retry_attempts, request, &mut sink)
                .await;
        return match result {
            // 正常结束：done 事件已由 sink 的 Finish 分支发出。
            Ok(output) => Ok(output.text.trim().to_string()),
            // 取消不是错误：emit done("cancelled")，返回已累积的部分文本。
            Err(err) if err.is_cancelled() => {
                sink.emit_done("cancelled");
                Ok(sink.full_text().trim().to_string())
            }
            Err(err) => {
                sink.emit_done("error");
                Err(err.to_string())
            }
        };
    }

    let output = generate_with_chat_provider(state.inner(), provider, retry_attempts, request)
        .await
        .map_err(|err| err.to_string())?;
    Ok(output.text.trim().to_string())
}

// ===== 流式调用 =====

/// 通用流式 chat 调用：组 `GenerateRequest` → 适配器流式 → `LensEventSink` emit 事件。
/// 复用 Lens owner 的 stream generation 作取消代号（lens-stream / lens-translate-stream 共用）。
/// 取消不是错误：emit done("cancelled") 并返回已累积的部分文本。
#[allow(clippy::too_many_arguments)]
#[cfg(feature = "desktop")]
pub async fn stream_chat_call(
    app: &AppHandle,
    state: &State<'_, AppState>,
    provider: &settings::ModelProvider,
    model: &str,
    system: String,
    messages: Vec<ModelMessage>,
    retry_attempts: usize,
    thinking: ThinkingChoice,
    image_id: &str,
    kind: &str,
    event_name: &str,
    usage_source: &str,
    usage_operation: &str,
) -> Result<String, String> {
    if model.trim().is_empty() {
        return Err("Please select a model first".to_string());
    }
    let request = GenerateRequest {
        model: model.to_string(),
        system,
        messages,
        tools: Vec::new(),
        options: thinking.apply(GenerateOptions::default()),
        metadata: legacy_request_metadata("Stream chat", usage_source, usage_operation),
    };
    let generation = state.lens().begin_stream();
    let mut sink = LensEventSink::new(
        |payload| {
            let _ = app.emit(event_name, payload);
        },
        image_id,
        kind,
        state.lens(),
        generation,
    );
    let result =
        stream_with_chat_provider(state.inner(), provider, retry_attempts, request, &mut sink)
            .await;
    match result {
        // 正常结束：done 事件已由 sink 的 Finish 分支发出。
        Ok(output) => Ok(output.text.trim().to_string()),
        Err(err) if err.is_cancelled() => {
            sink.emit_done("cancelled");
            Ok(sink.full_text().trim().to_string())
        }
        Err(err) => {
            sink.emit_done("error");
            Err(err.to_string())
        }
    }
}

/// 截图翻译合并模式流：单次调用模型，按 `<<<ORIGINAL>>>` 分隔符把 SSE delta 拆成两段。
/// 分隔符前的 chunk emit kind="translated"；分隔符后的 chunk emit kind="original"。
/// 返回 (translated, original) 完整文本。
///
/// 关键点：
/// - 分隔符可能跨 SSE chunk 边界 → 用 tail 缓冲住末尾 (SEPARATOR.len()-1) 字节防止把分隔符前缀当成译文 emit 出去
/// - tail 切片必须落在 UTF-8 char boundary，否则 String::drain 会 panic（用户截图常含 CJK，每字 3 字节）
#[allow(clippy::too_many_arguments)]
#[cfg(feature = "desktop")]
pub async fn stream_translate_combined(
    app: &AppHandle,
    state: &State<'_, AppState>,
    provider: &settings::ModelProvider,
    model: &str,
    system: String,
    messages: Vec<ModelMessage>,
    retry_attempts: usize,
    thinking: ThinkingChoice,
    image_id: &str,
    event_name: &str,
    usage_source: &str,
    usage_operation: &str,
) -> Result<(String, String), String> {
    if model.trim().is_empty() {
        return Err("Please select a model first".to_string());
    }
    let request = GenerateRequest {
        model: model.to_string(),
        system,
        messages,
        tools: Vec::new(),
        options: thinking.apply(GenerateOptions::default()),
        metadata: legacy_request_metadata(
            "Stream translate combined",
            usage_source,
            usage_operation,
        ),
    };
    let my_gen = state.lens().begin_stream();
    let mut sink = CombinedTranslateEventSink::new(
        |payload| {
            let _ = app.emit(event_name, payload);
        },
        image_id,
        state.lens(),
        my_gen,
    );
    let result =
        stream_with_chat_provider(state.inner(), provider, retry_attempts, request, &mut sink)
            .await;
    match result {
        // 正常结束：Finish 分支已 flush tail + emit done("done")。
        Ok(_) => Ok((sink.translated().to_string(), sink.original().to_string())),
        // 取消不是错误：flush tail 当译文 + emit done("cancelled")，返回部分结果。
        Err(err) if err.is_cancelled() => {
            sink.flush_tail_emit();
            sink.emit_done("cancelled");
            Ok((sink.translated().to_string(), sink.original().to_string()))
        }
        Err(err) => {
            sink.emit_done("error");
            Err(err.to_string())
        }
    }
}

// ===== StreamPart → Lens 事件桥（多协议适配器接入旧调用路径的 sink 层）=====

/// 取消哨兵文案：包含 "cancelled"，使 usage 记录层（`error_kind_from_message` /
/// `failure_status_from_message`）把该错误归类为 cancelled 而非 failure。
pub(crate) const STREAM_CANCELLED_SENTINEL: &str =
    "stream cancelled: superseded by a newer generation";

/// 代际失配时 sink 返回的取消错误。适配器的 `?` 会把它一路抛回调用方；
/// 调用方捕获 `is_cancelled()` 后按取消（正常收尾）而非错误处理。
pub(crate) fn stream_cancelled_error() -> ModelError {
    ModelError::with_kind(STREAM_CANCELLED_SENTINEL, ModelErrorKind::Cancelled)
}

/// 把模型适配器的 `StreamPart` 翻译成现有 Lens Tauri 事件 payload 的 sink。
/// 事件形状与 `stream_vision_response` 的 emit 逐字节一致（UI 契约不动）：
/// - `TextDelta`      → `{ imageId, kind, delta }`
/// - `ReasoningDelta` → `{ imageId, kind, delta: "", reasoningDelta }`
/// - `Finish`         → `{ imageId, kind, delta: "", done: true, reason: "done", full }`
///
/// 每次 emit 前通过 Lens owner 检查 stream generation：失配即返回 `Cancelled` 错。
/// 事件发送通过注入闭包完成（调用方包一层 `app.emit(event_name, …)`），便于脱离
/// `AppHandle` 单测。
#[cfg(feature = "desktop")]
pub(crate) struct LensEventSink<'a, F: FnMut(serde_json::Value) + Send> {
    emit_event: F,
    image_id: &'a str,
    kind: &'a str,
    generation_owner: &'a crate::lens::LensRuntimeState,
    my_generation: u64,
    full: String,
}

#[cfg(feature = "desktop")]
impl<'a, F: FnMut(serde_json::Value) + Send> LensEventSink<'a, F> {
    pub(crate) fn new(
        emit_event: F,
        image_id: &'a str,
        kind: &'a str,
        generation_owner: &'a crate::lens::LensRuntimeState,
        my_generation: u64,
    ) -> Self {
        Self {
            emit_event,
            image_id,
            kind,
            generation_owner,
            my_generation,
            full: String::new(),
        }
    }

    /// 已累积的完整文本（取消时调用方取部分结果用）。
    pub(crate) fn full_text(&self) -> &str {
        &self.full
    }

    /// 发出 done 事件（reason: "done"/"cancelled"/"error"）。Finish 分支与调用方收尾共用。
    pub(crate) fn emit_done(&mut self, reason: &str) {
        (self.emit_event)(serde_json::json!({
          "imageId": self.image_id,
          "kind": self.kind,
          "delta": "",
          "done": true,
          "reason": reason,
          "full": self.full.trim(),
        }));
    }

    fn is_stale(&self) -> bool {
        !self.generation_owner.is_stream_current(self.my_generation)
    }
}

#[cfg(feature = "desktop")]
impl<F: FnMut(serde_json::Value) + Send> StreamSink for LensEventSink<'_, F> {
    fn emit(&mut self, part: StreamPart) -> Result<(), ModelError> {
        if self.is_stale() {
            return Err(stream_cancelled_error());
        }
        match part {
            StreamPart::TextDelta { delta } => {
                if delta.is_empty() {
                    return Ok(());
                }
                self.full.push_str(&delta);
                (self.emit_event)(serde_json::json!({
                  "imageId": self.image_id, "kind": self.kind, "delta": delta,
                }));
            }
            StreamPart::ReasoningDelta { delta } => {
                if delta.is_empty() {
                    return Ok(());
                }
                (self.emit_event)(serde_json::json!({
                  "imageId": self.image_id,
                  "kind": self.kind,
                  "delta": "",
                  "reasoningDelta": delta,
                }));
            }
            StreamPart::Finish { .. } => {
                self.emit_done("done");
            }
            // 不传 tools，ToolCall* 不会出现。
            _ => {}
        }
        Ok(())
    }
}

/// 合并翻译流的一段拆分产物：分隔符前为译文、后为原文。
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(feature = "desktop")]
pub(crate) enum CombinedSplitPiece {
    Translated(String),
    Original(String),
}

/// `<<<ORIGINAL>>>` 拆分状态机（从 `stream_translate_combined` 的内联逻辑提炼，
/// 行为逐条对齐；本体的迁移在后续步骤完成）。
///
/// 关键点（与原实现一致）：
/// - 分隔符可能跨 delta 边界 → tail 缓冲住末尾 (SEPARATOR.len()-1) 字节，防止把分隔符
///   前缀当译文 emit 出去
/// - tail 切片必须落在 UTF-8 char boundary，否则 `String::drain` 会 panic
///   （用户截图常含 CJK，每字 3 字节）
/// - 分隔符命中时：前段 trim 尾部换行、后段 trim 头部换行（仅限同一 delta 内的相邻换行）
#[derive(Debug, Default)]
#[cfg(feature = "desktop")]
pub(crate) struct CombinedTranslateSplitter {
    tail: String,
    sep_seen: bool,
    translated: String,
    original: String,
}

#[cfg(feature = "desktop")]
impl CombinedTranslateSplitter {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// 喂入一段文本增量，返回本次可安全发出的拆分片段（可能为空）。
    pub(crate) fn push(&mut self, delta: &str) -> Vec<CombinedSplitPiece> {
        let mut out = Vec::new();
        if delta.is_empty() {
            return out;
        }
        if self.sep_seen {
            self.original.push_str(delta);
            out.push(CombinedSplitPiece::Original(delta.to_string()));
            return out;
        }

        let sep = COMBINED_TRANSLATE_SEPARATOR;
        let sep_len = sep.len();
        self.tail.push_str(delta);
        if let Some(idx) = self.tail.find(sep) {
            // 分隔符命中：拆 before / after，trim 掉分隔符相邻的换行，分别发出
            let before: String = self.tail.drain(..idx).collect();
            // 移除分隔符本身
            self.tail.drain(..sep_len);
            let after: String = std::mem::take(&mut self.tail);

            let before_emit = before.trim_end_matches('\n').to_string();
            if !before_emit.is_empty() {
                self.translated.push_str(&before_emit);
                out.push(CombinedSplitPiece::Translated(before_emit));
            }
            self.sep_seen = true;
            let after_emit = after.trim_start_matches('\n').to_string();
            if !after_emit.is_empty() {
                self.original.push_str(&after_emit);
                out.push(CombinedSplitPiece::Original(after_emit));
            }
        } else {
            // 没命中：emit 安全前缀（保留末尾 sep_len-1 字节防止跨 delta 分隔符被切碎）
            let max_emit = self.tail.len().saturating_sub(sep_len.saturating_sub(1));
            if max_emit == 0 {
                return out;
            }
            // 找一个合法 char boundary（CJK 字符多字节，不能切到字符中间）
            let mut safe = max_emit;
            while safe > 0 && !self.tail.is_char_boundary(safe) {
                safe -= 1;
            }
            if safe == 0 {
                return out;
            }
            let to_emit: String = self.tail.drain(..safe).collect();
            self.translated.push_str(&to_emit);
            out.push(CombinedSplitPiece::Translated(to_emit));
        }
        out
    }

    /// 流结束/取消时把残留 tail 当译文 flush（避免末尾几个字符丢失）。
    /// 与原实现一致：仅在分隔符尚未出现且 tail 非空时有内容。
    pub(crate) fn flush_tail(&mut self) -> Option<String> {
        if self.sep_seen || self.tail.is_empty() {
            return None;
        }
        let tail = std::mem::take(&mut self.tail);
        self.translated.push_str(&tail);
        Some(tail)
    }

    /// 已累积的完整译文（含已 flush 的 tail）。
    pub(crate) fn translated(&self) -> &str {
        &self.translated
    }

    /// 已累积的完整原文。
    pub(crate) fn original(&self) -> &str {
        &self.original
    }
}

/// 合并翻译流的事件桥 sink：`TextDelta` 经 `CombinedTranslateSplitter` 拆成
/// kind="translated"/"original" 两种事件再转发。事件形状与 `stream_translate_combined`
/// 现有 emit 逐字节一致：
/// - 译文段  → `{ imageId, kind: "translated", delta }`
/// - 原文段  → `{ imageId, kind: "original", delta }`
/// - 推理链  → `{ imageId, kind: "translated", delta: "", reasoningDelta }`
/// - done    → `{ imageId, delta: "", done: true, reason }`（`Finish` 时 flush tail 后 reason="done"）
///
/// 与 `LensEventSink` 相同的代际取消语义。
#[cfg(feature = "desktop")]
pub(crate) struct CombinedTranslateEventSink<'a, F: FnMut(serde_json::Value) + Send> {
    emit_event: F,
    image_id: &'a str,
    generation_owner: &'a crate::lens::LensRuntimeState,
    my_generation: u64,
    splitter: CombinedTranslateSplitter,
}

#[cfg(feature = "desktop")]
impl<'a, F: FnMut(serde_json::Value) + Send> CombinedTranslateEventSink<'a, F> {
    pub(crate) fn new(
        emit_event: F,
        image_id: &'a str,
        generation_owner: &'a crate::lens::LensRuntimeState,
        my_generation: u64,
    ) -> Self {
        Self {
            emit_event,
            image_id,
            generation_owner,
            my_generation,
            splitter: CombinedTranslateSplitter::new(),
        }
    }

    pub(crate) fn translated(&self) -> &str {
        self.splitter.translated()
    }

    pub(crate) fn original(&self) -> &str {
        self.splitter.original()
    }

    fn is_stale(&self) -> bool {
        !self.generation_owner.is_stream_current(self.my_generation)
    }

    fn emit_piece(&mut self, piece: CombinedSplitPiece) {
        let (kind, delta) = match piece {
            CombinedSplitPiece::Translated(delta) => ("translated", delta),
            CombinedSplitPiece::Original(delta) => ("original", delta),
        };
        (self.emit_event)(serde_json::json!({
          "imageId": self.image_id, "kind": kind, "delta": delta,
        }));
    }

    /// 把残留 tail 当译文 flush 并发出对应事件（done/cancel 收尾共用）。
    pub(crate) fn flush_tail_emit(&mut self) {
        if let Some(tail) = self.splitter.flush_tail() {
            self.emit_piece(CombinedSplitPiece::Translated(tail));
        }
    }

    /// 发出 done 事件（reason: "done" / "cancelled" / "error"，由调用方收尾时定）。
    pub(crate) fn emit_done(&mut self, reason: &str) {
        (self.emit_event)(serde_json::json!({
          "imageId": self.image_id, "delta": "", "done": true, "reason": reason,
        }));
    }
}

#[cfg(feature = "desktop")]
impl<F: FnMut(serde_json::Value) + Send> StreamSink for CombinedTranslateEventSink<'_, F> {
    fn emit(&mut self, part: StreamPart) -> Result<(), ModelError> {
        if self.is_stale() {
            return Err(stream_cancelled_error());
        }
        match part {
            StreamPart::TextDelta { delta } => {
                for piece in self.splitter.push(&delta) {
                    self.emit_piece(piece);
                }
            }
            StreamPart::ReasoningDelta { delta } => {
                if delta.is_empty() {
                    return Ok(());
                }
                // 推理链 emit（恒定 kind="translated"，前端在主面板渲染）
                (self.emit_event)(serde_json::json!({
                  "imageId": self.image_id,
                  "kind": "translated",
                  "delta": "",
                  "reasoningDelta": delta,
                }));
            }
            StreamPart::Finish { .. } => {
                self.flush_tail_emit();
                self.emit_done("done");
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ===== LensEventSink / CombinedTranslateSplitter（StreamPart → 事件桥）=====

    #[cfg(feature = "desktop")]
    const TEST_SEP: &str = "<<<ORIGINAL>>>";

    #[cfg(feature = "desktop")]
    fn text_delta(delta: &str) -> StreamPart {
        StreamPart::TextDelta {
            delta: delta.to_string(),
        }
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn lens_event_sink_translates_stream_parts_to_event_payloads() {
        let generation = crate::lens::LensRuntimeState::default();
        let current = generation.begin_stream();
        let mut events: Vec<serde_json::Value> = Vec::new();
        {
            let mut sink = LensEventSink::new(
                |payload| events.push(payload),
                "img-1",
                "answer",
                &generation,
                current,
            );
            sink.emit(text_delta("Hello")).unwrap();
            sink.emit(StreamPart::ReasoningDelta {
                delta: "thinking...".to_string(),
            })
            .unwrap();
            sink.emit(text_delta(" world")).unwrap();
            sink.emit(StreamPart::Finish {
                reason: crate::chat::model::FinishReason::from_openai("done"),
                full: "Hello world".to_string(),
            })
            .unwrap();
            assert_eq!(sink.full_text(), "Hello world");
        }
        // 形状与 stream_vision_response 的 emit 逐字节一致。
        assert_eq!(
            events,
            vec![
                serde_json::json!({ "imageId": "img-1", "kind": "answer", "delta": "Hello" }),
                serde_json::json!({
                  "imageId": "img-1", "kind": "answer", "delta": "", "reasoningDelta": "thinking..."
                }),
                serde_json::json!({ "imageId": "img-1", "kind": "answer", "delta": " world" }),
                serde_json::json!({
                  "imageId": "img-1", "kind": "answer", "delta": "", "done": true,
                  "reason": "done", "full": "Hello world"
                }),
            ]
        );
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn lens_event_sink_cancelled_generation_errors_on_first_emit() {
        let generation = crate::lens::LensRuntimeState::default();
        let previous = generation.begin_stream();
        generation.cancel_stream();
        let mut events: Vec<serde_json::Value> = Vec::new();
        let mut sink = LensEventSink::new(
            |payload| events.push(payload),
            "img-1",
            "answer",
            &generation,
            previous,
        );
        let err = sink.emit(text_delta("Hello")).unwrap_err();
        assert!(err.is_cancelled());
        assert!(events.is_empty());
        // usage 记录层按同一哨兵归类为 cancelled。
        assert_eq!(
            crate::usage::failure_status_from_message(&err.to_string()),
            "cancelled"
        );
        assert_eq!(
            crate::usage::error_kind_from_message(&err.to_string()),
            "cancelled"
        );
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn combined_sink_cancelled_generation_errors_on_first_emit() {
        let generation = crate::lens::LensRuntimeState::default();
        let previous = generation.begin_stream();
        generation.cancel_stream();
        let mut events: Vec<serde_json::Value> = Vec::new();
        let mut sink = CombinedTranslateEventSink::new(
            |payload| events.push(payload),
            "img-1",
            &generation,
            previous,
        );
        let err = sink.emit(text_delta("你好")).unwrap_err();
        assert!(err.is_cancelled());
        assert!(events.is_empty());
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn combined_splitter_separator_across_delta_boundary() {
        let mut splitter = CombinedTranslateSplitter::new();
        let mut pieces = Vec::new();
        // 分隔符被拆成三段跨 delta 到达。
        pieces.extend(splitter.push("译文<<<ORI"));
        pieces.extend(splitter.push("GIN"));
        pieces.extend(splitter.push("AL>>>原文"));
        assert_eq!(
            pieces,
            vec![
                CombinedSplitPiece::Translated("译文".to_string()),
                CombinedSplitPiece::Original("原文".to_string()),
            ]
        );
        assert!(splitter.flush_tail().is_none());
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn combined_splitter_holds_separator_prefix_in_tail() {
        let mut splitter = CombinedTranslateSplitter::new();
        // "<<<ORI" 是分隔符前缀（< sep_len-1 字节），必须整个扣在 tail 里不发出。
        let pieces = splitter.push("<<<ORI");
        assert!(pieces.is_empty());
        // 后续证明它确实是分隔符 → 不应有任何 Translated 泄漏。
        let pieces = splitter.push("GINAL>>>after");
        assert_eq!(
            pieces,
            vec![CombinedSplitPiece::Original("after".to_string())]
        );
        assert_eq!(splitter.translated(), "");
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn combined_splitter_separator_prefix_turns_out_to_be_text() {
        let mut splitter = CombinedTranslateSplitter::new();
        // 前缀最终不是分隔符 → 之后作为译文正常放行。
        let mut pieces = Vec::new();
        pieces.extend(splitter.push("<<<ORI"));
        pieces.extend(splitter.push("X more text"));
        let flushed = splitter.flush_tail();
        let mut all = String::new();
        for piece in &pieces {
            match piece {
                CombinedSplitPiece::Translated(t) => all.push_str(t),
                CombinedSplitPiece::Original(_) => panic!("unexpected original piece"),
            }
        }
        if let Some(tail) = flushed {
            all.push_str(&tail);
        }
        assert_eq!(all, "<<<ORIX more text");
        assert_eq!(splitter.translated(), "<<<ORIX more text");
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn combined_splitter_cjk_multibyte_boundary_does_not_panic() {
        // tail 安全前缀切点落在 CJK 多字节字符中间时必须回退到 char boundary。
        // 构造:tail 长度略大于 sep_len-1 且切点在"文"三字节内。
        let mut splitter = CombinedTranslateSplitter::new();
        let mut emitted = String::new();
        for delta in ["这是一段很长的中文译文", "继", "续", "累积文本"] {
            for piece in splitter.push(delta) {
                match piece {
                    CombinedSplitPiece::Translated(t) => emitted.push_str(&t),
                    CombinedSplitPiece::Original(_) => panic!("unexpected original piece"),
                }
            }
        }
        if let Some(tail) = splitter.flush_tail() {
            emitted.push_str(&tail);
        }
        assert_eq!(emitted, "这是一段很长的中文译文继续累积文本");
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn combined_splitter_separator_exactly_at_delta_end() {
        let mut splitter = CombinedTranslateSplitter::new();
        let mut pieces = Vec::new();
        pieces.extend(splitter.push(&format!("译文\n{TEST_SEP}")));
        pieces.extend(splitter.push("\n原文"));
        // 与旧实现逐字节对齐：trim 换行只发生在"分隔符所在的同一 delta"内；
        // 分隔符恰好收在 delta 末尾时，下一 delta 的开头换行原样透传（前端渲染时无感）。
        assert_eq!(
            pieces,
            vec![
                CombinedSplitPiece::Translated("译文".to_string()),
                CombinedSplitPiece::Original("\n原文".to_string()),
            ]
        );
        assert_eq!(splitter.translated(), "译文");
        assert_eq!(splitter.original(), "\n原文");
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn combined_splitter_flush_tail_preserves_trailing_chars() {
        // 无分隔符的流：结束时残留 tail 必须 flush 为译文（对齐旧取消/结束语义）。
        let mut splitter = CombinedTranslateSplitter::new();
        let mut emitted = String::new();
        for piece in splitter.push("整段没有分隔符的译文") {
            match piece {
                CombinedSplitPiece::Translated(t) => emitted.push_str(&t),
                CombinedSplitPiece::Original(_) => panic!("unexpected original piece"),
            }
        }
        let tail = splitter.flush_tail().expect("tail should flush");
        emitted.push_str(&tail);
        assert_eq!(emitted, "整段没有分隔符的译文");
        // flush 后再 flush 为空。
        assert!(splitter.flush_tail().is_none());
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn combined_sink_emits_split_events_and_done() {
        let generation = crate::lens::LensRuntimeState::default();
        let current = generation.begin_stream();
        let mut events: Vec<serde_json::Value> = Vec::new();
        {
            let mut sink = CombinedTranslateEventSink::new(
                |payload| events.push(payload),
                "img-9",
                &generation,
                current,
            );
            sink.emit(text_delta(&format!("你好\n{TEST_SEP}\nHello")))
                .unwrap();
            sink.emit(StreamPart::Finish {
                reason: crate::chat::model::FinishReason::from_openai("done"),
                full: String::new(),
            })
            .unwrap();
            assert_eq!(sink.translated(), "你好");
            assert_eq!(sink.original(), "Hello");
        }
        assert_eq!(
            events,
            vec![
                serde_json::json!({ "imageId": "img-9", "kind": "translated", "delta": "你好" }),
                serde_json::json!({ "imageId": "img-9", "kind": "original", "delta": "Hello" }),
                serde_json::json!({ "imageId": "img-9", "delta": "", "done": true, "reason": "done" }),
            ]
        );
    }
}
