//! Thin Tauri command & `AppHandle` adapter over `kivio_chat_core::memory`.

pub use kivio_chat_core::memory::{
    l1_prompt_block_at, lock_memory, memory_dir_at, read_all_at, read_layer_at, save_layer_at,
    save_layer_at_with_expected, tool_modify_at, ChatMemoryState, MemoryLayer, MemoryLayerContent,
    MemoryModifyArgs, DIRECTORY, L1_MAX_BYTES,
};

use std::path::PathBuf;

use crate::host::{AppHandle, Manager};
use crate::mcp::types::McpToolCallResult;
use serde_json::Value;
#[cfg(feature = "desktop")]
use tauri_plugin_shell::ShellExt;

fn to_mcp_result(output: kivio_chat_core::types::ToolOutput) -> McpToolCallResult {
    McpToolCallResult {
        content: output.content,
        is_error: output.is_error,
        raw: output.raw,
        artifacts: output.artifacts,
        structured_content: output.structured_content,
        follow_up_user_messages: Vec::new(),
    }
}

pub fn memory_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let base = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("app_data_dir unavailable: {e}"))?;
    memory_dir_at(&base)
}

pub fn read_layer(app: &AppHandle, layer: MemoryLayer) -> Result<MemoryLayerContent, String> {
    read_layer_at(&memory_dir(app)?, layer)
}

pub fn read_all(app: &AppHandle) -> Result<ChatMemoryState, String> {
    read_all_at(&memory_dir(app)?)
}

pub fn save_layer(
    app: &AppHandle,
    layer: MemoryLayer,
    content: &str,
) -> Result<MemoryLayerContent, String> {
    save_layer_at(&memory_dir(app)?, layer, content)
}

pub fn l1_prompt_block(app: &AppHandle) -> Result<Option<String>, String> {
    l1_prompt_block_at(&memory_dir(app)?)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub(crate) fn chat_memory_get(app: AppHandle) -> Result<ChatMemoryState, String> {
    read_all(&app)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub(crate) fn chat_memory_save(
    app: AppHandle,
    layer: String,
    content: String,
    expected_content: String,
) -> Result<MemoryLayerContent, String> {
    save_layer_at_with_expected(
        &memory_dir(&app)?,
        MemoryLayer::from_str(&layer)?,
        &content,
        Some(&expected_content),
    )
}

#[cfg(feature = "desktop")]
#[tauri::command]
#[allow(deprecated)]
pub(crate) fn chat_memory_open_folder(app: AppHandle) -> Result<serde_json::Value, String> {
    let dir = memory_dir(&app)?;
    let dir_str = dir.display().to_string();
    app.desktop()?
        .shell()
        .open(dir_str.clone(), None)
        .map_err(|e| e.to_string())?;
    Ok(serde_json::json!({
        "success": true,
        "path": dir_str,
    }))
}

pub fn tool_read(app: &AppHandle, arguments: &Value) -> Result<McpToolCallResult, String> {
    kivio_chat_core::memory::tool_read_at(&memory_dir(app)?, arguments).map(to_mcp_result)
}

pub fn tool_search(app: &AppHandle, arguments: &Value) -> Result<McpToolCallResult, String> {
    kivio_chat_core::memory::tool_search_at(&memory_dir(app)?, arguments).map(to_mcp_result)
}

pub fn tool_modify(app: &AppHandle, arguments: &Value) -> Result<McpToolCallResult, String> {
    kivio_chat_core::memory::tool_modify_at(&memory_dir(app)?, arguments).map(to_mcp_result)
}
