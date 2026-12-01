//! Android 版 `dock` 模块：桌面 Dock 面板（文件树 / Git 面板 / PR / PTY 终端 / 变更监听）
//! 在 Android 上不参与编译，但上游的非面板逻辑——orchestration 的工作树解析、
//! app_mcp 的 workspace 工具、附件「用系统默认程序打开」——都依赖这里的 git 封装与
//! 路径规整，而它们只是 std + 命令行调用，跨平台可用。因此 Android 只编译这两个子模块，
//! 命令注册表里依然没有 Dock 相关命令。

#[path = "dock/fs.rs"]
pub mod fs;

#[path = "dock/git.rs"]
pub mod git;
