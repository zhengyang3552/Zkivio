# Kivio Host Core

这个 Rust 库提供同一台执行设备内共享的状态。每台宿主独立持有自己的目录锁、会话轮次和命令记录。连接同一宿主的客户端不创建第二份写入服务。

| 模块 | 负责 | 调用约束 |
| --- | --- | --- |
| [ownership](src/ownership.rs) | 排他目录锁、可撤销写入许可、运行描述 | 持锁对象跟随宿主存活。嵌入方驱动 `wait_for_loss()`，返回 `true` 时停止服务。正常释放返回 `false` |
| [storage](src/storage.rs) | 私有文件原子写入、环境 ID 和客户端存储 | 私有数据位于应用数据目录。认证与本机后台复用由应用层处理 |
| [shell](src/shell.rs) | 持久命令受理、回执、增量事件和快照恢复 | 用持锁对象打开数据库。命令已受理且结果未知时，先核对原命令和业务对象，切勿换编号自动重做 |
| [turns](src/turns.rs) | 发送预留、并行回复、取消、SDK 运行控制 | 每个回复只退役自己的代次。定时任务的中断必须携带原发送预留编号 |
| [context](src/context.rs) | 请求上下文的观测值和持久化表示 | 后到的旧报告不能取代新生命周期里的测量 |

[重启集成测试](tests/host_restart.rs)展示如何持锁、受理命令、取消、释放和重新接管。测试专用的 `test-support` 特性允许使用隔离的存储夹具，生产宿主必须传入目录所有者。

在仓库根目录运行以下命令可单独验证核心库。

```sh
cargo test --locked --manifest-path crates/kivio-host-core/Cargo.toml
cargo tree --locked --manifest-path crates/kivio-host-core/Cargo.toml --edges normal,build --prefix none
```

完整服务的网络监听、模型配置、会话正文提交、审批、定时执行和 Bot 由[共享生命周期](../../src-tauri/src/host_lifecycle.rs)组装。[独立宿主](../../docs/design/kivio-platform/standalone-host.md)通过 Tokio 运行，桌面入口通过 Tauri 运行。参见[第二阶段执行边界](../../docs/design/kivio-platform/stage-2.md)。
