//! Optional programming operations shared with the desktop host.
//! The host selects tools, resolves authorized paths, and owns process policy.
//! None of these operations is registered with an agent implicitly.

pub mod files;
pub mod shell;

/// Above this size a file is read through the streaming line-window reader
/// instead of being slurped into memory. NOT an output budget — that is
/// [`TOOL_OUTPUT_MAX_BYTES`], which applies to every read regardless of size.
pub const MAX_READ_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// 工具输出的统一上限，照抄 pi `core/tools/truncate.ts` 的 `DEFAULT_MAX_LINES` /
/// `DEFAULT_MAX_BYTES`：**行数和字节数谁先到算谁**，且永远只返回完整行。
///
/// pi 的规范是「每个工具的输出出口都过一遍 truncate」。Kivio 的 `run_command`
/// 早就在用这两个数（tail 方向），但 `read` 一直没有出口上限：一次 `read` 能把
/// 2MB 的长行文件整个灌进上下文（≈50 万 token），连读几个这样的文件就把请求撑到
/// 供应商静默返回 200 + 空正文——表现为「模型返回了空响应」，实为框架没有地板。
pub const TOOL_OUTPUT_MAX_LINES: usize = 2_000;
pub const TOOL_OUTPUT_MAX_BYTES: usize = 50 * 1024;
