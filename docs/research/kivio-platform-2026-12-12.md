# Kivio 平台架构调研与验证记录

2026-12-12 · [目标设计](../design/kivio-platform/README.md) · [迁移与验收](../design/kivio-platform/delivery.md)

主仓 HEAD 为 `14004897eec97cfc9294faf8056876ea6ccebfdd`。调研时工作区已有未提交的 SDK、聊天、Bot、外部 CLI 和前端改动。下述本地源码检查与测试基于当时的工作区，不能据此为干净提交或已发布版本背书。外部项目只做源码与文档对照，未运行它们的应用。

## 四个参考项目的不同价值

每个项目的链接固定到本次读取的提交。参照的是行为、约束及故障处理方式。下列“建议”均需在 Kivio 自己的持久化与权限结构中验证。

### T3 Code · 宿主与控制端

| 源码观察 | Kivio 取舍 |
| --- | --- |
| [架构说明](https://github.com/pingdotgg/t3code/blob/7da7ba434228a41a5d7e37ee70e0000707891e23/docs/internals/01_architecture.md)和[远程设计](https://github.com/pingdotgg/t3code/blob/7da7ba434228a41a5d7e37ee70e0000707891e23/docs/internals/05_remote.md)将执行、文件和持久状态留在宿主。线路可以改变，环境身份保持稳定 | 复用现有环境注册表。操作层先绑定宿主，线路层只负责连接它。桌面本机调用保留直接路径 |
| [待发策略](https://github.com/pingdotgg/t3code/blob/7da7ba434228a41a5d7e37ee70e0000707891e23/packages/client-runtime/src/state/threadOutbox.ts#L26-L51)对创建等待实时列表，对已有对象区分局部缺失和确认删除 | 对照 [Kivio 待发逻辑](../../src/environment-runtime/threadOutbox.ts)已经有类似判断。重点转向真实创建链路。此次检索到的 ThreadOutboxStore 实例化在测试中，不能据此判断所有 UI 写入经过它 |
| [EventSink](https://github.com/pingdotgg/t3code/blob/7da7ba434228a41a5d7e37ee70e0000707891e23/apps/server/src/orchestration-v2/EventSink.ts#L842-L913)读取已有回执、争取命令唯一受理权。[事务内写待办](https://github.com/pingdotgg/t3code/blob/7da7ba434228a41a5d7e37ee70e0000707891e23/apps/server/src/orchestration-v2/EventSink.ts#L580-L610)和 [EffectWorker](https://github.com/pingdotgg/t3code/blob/7da7ba434228a41a5d7e37ee70e0000707891e23/apps/server/src/orchestration-v2/EffectWorker.ts#L866-L956)把待执行工作和进程执行分开 | 优先对创建和发送建立唯一受理、关联记录和崩溃核对。Kivio 同时使用文件与 SQLite，不能假设一次 SQL 事务覆盖全部动作。无需先移植完整事件系统 |
| [代理适配](https://github.com/pingdotgg/t3code/blob/7da7ba434228a41a5d7e37ee70e0000707891e23/docs/internals/03_providers.md)区分程序身份、实例和原生引用。[PeerThreadRelay](https://github.com/pingdotgg/t3code/blob/7da7ba434228a41a5d7e37ee70e0000707891e23/apps/server/src/peer/PeerThreadRelay.ts#L34-L65)复用线程数据结构 | Kivio 已有模型供应商与外部运行时两层概念。保留命名。远程只读观察可以复用既有对话展示，写入和查看分别鉴权 |

### Orca · 长期身份与跨机回复

- [Bot 说明](https://github.com/stablyai/orca/blob/e3f3ed4160919784637b4010601fac5b1eb28710/docs/site/content/docs/bots/index.mdx#L9-L31)将身份、记忆、指定机器与驱动代理分开。[跨机群组](https://github.com/stablyai/orca/blob/e3f3ed4160919784637b4010601fac5b1eb28710/docs/site/content/docs/bots/index.mdx#L72-L76)有主持机器和客户端写入限制。Kivio 的手机直接控制获准 Bot 应独立成立，避免群组成为前提。
- [跨机消息指南](https://github.com/stablyai/orca/blob/e3f3ed4160919784637b4010601fac5b1eb28710/src/cli/skills/guides/orchestration/references/placement-and-remote.md#L159-L183)区分在其他环境执行命令和投递带回信地址的消息。Kivio 的工作区迁移、线程委托和 Bot 私聊也需要分别描述。
- [远程投递](https://github.com/stablyai/orca/blob/e3f3ed4160919784637b4010601fac5b1eb28710/src/main/bots/bot-group-remote.ts#L169-L242)用目标 Bot ID 和请求 ID，区分受理前拒绝与无法确定是否送达。[答复查找](https://github.com/stablyai/orca/blob/e3f3ed4160919784637b4010601fac5b1eb28710/src/main/bots/bot-group-remote-answers.ts#L88-L115)把来源、环境和请求一起核对。[群组消息处理](https://github.com/stablyai/orca/blob/e3f3ed4160919784637b4010601fac5b1eb28710/src/main/bots/bot-group-delivery.ts#L39-L102)区分新发送和重放。Kivio 先将这些规则用于一对一，复用本地私聊与编排队列。

### Pi · 循环、编程工具与入口

- [Agent 循环](https://github.com/earendil-works/pi/blob/8d3d0b452c1f4fabe4bdd277df1a5dc616523fc2/packages/agent/src/agent-loop.ts#L177-L322)在工具执行和准备结束的不同位置检查运行中引导与后续输入。Kivio 可用相同场景测试输入顺序，保留自身注入协议。
- [会话装配](https://github.com/earendil-works/pi/blob/8d3d0b452c1f4fabe4bdd277df1a5dc616523fc2/packages/coding-agent/src/core/sdk.ts#L191-L206)选择工作目录和会话管理器，组合 [Agent 与 AgentSession](https://github.com/earendil-works/pi/blob/8d3d0b452c1f4fabe4bdd277df1a5dc616523fc2/packages/coding-agent/src/core/sdk.ts#L403-L470)。[工具组合](https://github.com/earendil-works/pi/blob/8d3d0b452c1f4fabe4bdd277df1a5dc616523fc2/packages/coding-agent/src/core/tools/index.ts#L195-L216)区分编程与只读能力。[会话实现](https://github.com/earendil-works/pi/blob/8d3d0b452c1f4fabe4bdd277df1a5dc616523fc2/packages/coding-agent/src/core/agent-session.ts#L2450-L2480)提供不同输入行为。对 Kivio 而言，可以共享编程工具并保留 CLI 和桌面各自的交互、持久化与权限来源。
- 本次调研对象为 Pi 上游。Kivio 内置子代理按 [ADR 0007](../adr/0007-subagents-follow-omp.md)采用 OMP 语义。不能据 Pi 的实现覆盖该决定。

### Codex · 单轮执行、工具授权和精确中断

- [单轮执行](https://github.com/openai/codex/blob/cc02805fc5bdf6690c3aae14678d5785c55909f8/codex-rs/core/src/session/turn.rs#L234-L290)在轮次中处理上下文条件与压缩策略。[工具执行协调](https://github.com/openai/codex/blob/cc02805fc5bdf6690c3aae14678d5785c55909f8/codex-rs/core/src/tools/orchestrator.rs#L107-L187)处理权限、执行环境和尝试。借鉴点是让审批针对具体动作，恢复时重新核对权限，不能让每个 UI 入口自行判断。
- [引导及中断契约](https://github.com/openai/codex/blob/cc02805fc5bdf6690c3aae14678d5785c55909f8/codex-rs/app-server-protocol/src/protocol/v2/turn.rs#L333-L384)指明线程及预期轮次。Kivio 应验证手机针对旧轮的停止、审批、引导不会命中新轮。沿用现有运行标识，无需照抄对方协议。

## Kivio 的现状与证据等级

| 观察 | 证据与局限 | 影响 |
| --- | --- | --- |
| 两份 SDK 源码有差异 | [独立仓来源](https://github.com/kivio-app/kivio-agent-sdk/blob/7706c601cf4f6415692435e7b84e18800b574425/docs/origin.md)及[独立仓模块](https://github.com/kivio-app/kivio-agent-sdk/blob/7706c601cf4f6415692435e7b84e18800b574425/src/agent/mod.rs)与[主仓模块](../../crates/kivio-agent-sdk/src/agent/mod.rs)对比。主仓导出 InjectionSources、InjectionQueue 等，独立仓该提交没有这些导出。两边包版本都标作 0.1.0-alpha.1 | 仅靠版本号复现不了桌面端编程行为。记录公开接口、来源和消费端验证 |
| 运行循环已抽离，工具仍有宿主依赖 | [循环重导出](../../src-tauri/src/chat/agent/loop_.rs)、[文件工具](../../crates/kivio-tools/src/native_tools/files.rs)、[Shell 工具](../../crates/kivio-tools/src/native_tools/shell.rs)、[子代理执行器](../../src-tauri/src/chat/sub_agent/executor.rs) | 先复用工具行为。避免改写已经独立的 SDK 循环 |
| 等待连接时改变了写入目标 | 见下方独立复现。只确认了创建对话，不泛化到其他操作 | 最早可交付的修复。其他写入逐个增加对照 |
| 复用守护进程仍可能写恢复状态 | [桌面启动](../../src-tauri/src/lib.rs#L537-L639)加载[定时任务](../../src-tauri/src/scheduled_tasks/mod.rs#L81-L104)和[编排队列](../../src-tauri/src/chat/orchestration_queue.rs#L945-L979)。加载中处理未终态，即使后面跳过了启动调度器 | 静态风险。需真实双进程验证是否覆盖在途状态 |
| 持久本机管理凭据经过前端启动对象 | [Rust 启动返回](../../crates/kivio-remote/src/kivio_link/ownership.rs#L404-L448)与[前端接收](../../src/environment-runtime/registry.ts#L331-L332)可见同一字段。这里只检查代码，未读取本机凭据 | 与[工程规范](../engineering-standards.md)的凭据边界存在冲突。将复用认证留在 Rust，单独验证重连、注销和序列化结果 |
| 回执与真实执行存在间隔 | [查询、调用和记录](../../crates/kivio-remote/src/remote_web/server.rs#L1158-L1218)为分开的操作。[回执主键](../../crates/kivio-host-core/src/shell.rs#L602-L612)只能证明记录唯一 | 并发和中途退出属于待验证风险。不能据此断言每种业务都会重复执行 |
| 同机私聊与跨机线程委托各有基础 | [私聊定义](../prd/bot-direct-messaging.md)、[私聊投递](../../src-tauri/src/bots/direct.rs)、[远程委托](../../src-tauri/src/app_mcp/peers.rs)、[线程观察](../../crates/kivio-work/src/peer_handoff/relay.rs) | 尚未验证两个真实宿主按 Bot 身份往返。不能把普通线程委托当作已验收的 Bot 协作 |
| 无窗口运行和无桌面依赖是两项能力 | [无头启动入口](../../src-tauri/src/lib.rs#L1350-L1396)仍使用 Tauri Builder | Linux 无显示环境的安装、启动与任务恢复单列验收，不能从函数名推断已经通过 |

## 验证记录

| 本次实际执行 | 结果 | 覆盖范围 |
| --- | --- | --- |
| `npm run architecture:check` | 20 项通过，架构与工程规则检查通过 | 仓库自动规则，不能证明业务操作归属 |
| `CARGO_NET_OFFLINE=true python3 scripts/check-agent-sdk.py` | 通过 | SDK 默认、完整特性和独立消费端的依赖边界 |
| `cargo test --locked --offline --manifest-path tests/fixtures/agent-sdk-consumer/Cargo.toml --test agent_session --test snapshot --test injections --test context --jobs 2` | 59 项通过 | 主仓 SDK 的会话 16、快照 6、注入 27、上下文 10 |
| `npm test -- src/environment-runtime --minWorkers=1 --maxWorkers=2` | 26 项通过 | 环境管理、线路、恢复、待发策略和协议 |
| `npm test -- src/api/remoteBridge.test.ts src/api/chatProtocol.test.ts --minWorkers=1 --maxWorkers=2` | 47 项通过 | 远程桥接 14、聊天协议 33 |
| 临时 Vitest 场景，实际聊天 API 和桌面桥接，模拟连接 | 2 项通过，1 项失败 | 只模拟了 A 和 B 的连接，未向真实机器发送任何指令 |

### 切机复现步骤

采用 [chatApi](../../src/chat/api.ts)、[环境注册表](../../src/environment-runtime/registry.ts)和[桌面桥接](../../src/environment-runtime/activeEnvironmentBridge.ts)。使用内存凭据、模拟 Tauri 接口与连接管理器。记录每个模拟连接收到的 `chat_create_conversation` 的目标及文件夹。临时测试未纳入仓库的默认测试集。

1. A 处于连接中，尚无可用会话。B 已连接。选中 A 并安装桌面桥接。
2. 调用 `chatApi.createConversation(undefined, undefined, 'draft-for-A')`，不等待返回。先确认没有任何 RPC 发出。
3. 选中 B，再切回 A 并通知 A 恢复。等原始请求结束，检查 B 收到的所有创建请求。
4. 预期 B 的记录为空，允许 A 被取消或仅在 A 恢复。实际 B 收到一条文件夹为 `draft-for-A` 的创建请求。
5. 两个对照均通过。始终选中 A 并恢复只会在 A 创建一次。先选中 B 再创建的新请求只会到 B。

[等待活动连接](../../src/environment-runtime/activeEnvironmentBridge.ts#L305-L346)会在订阅更新时重新取当前会话，[发送位置](../../src/environment-runtime/activeEnvironmentBridge.ts#L688-L699)直接使用其返回值。由此可解释为何切回 A 也无法撤回已经选定的 B。后续修复时将该场景加入正式测试，补充取消、附件与迟到响应。

未运行完整应用的 Rust 测试、真实模型对比、真实 CLI 协作、桌面 UI、Windows 与 Mac 双机、手机或 Linux 云端部署。上表是规划基线，不能替代实施验收。
