# 第二阶段 · 固定执行宿主与共享编程能力

2026-12-12 · [总体架构](README.md) · [迁移顺序和验收场景](delivery.md) · [调研与改动前基线](../../research/kivio-platform-2026-12-12.md)

这一阶段覆盖第 1 至 4 批。用一个场景检查边界。你在 Windows 上让 Mac 的 Bot B 改代码，随后切回 Windows 的 Bot A。B 的代理、工作目录和运行仍归 Mac。已受理的命令继续由 Mac 执行，A 的窗口不会收到 B 的草稿或审批。手机接入同一宿主时也要遵守它的权限。A 主动委托 B 和云端 Bot C 属于第三阶段。

## 五项架构问题复核

本次在 `a29cf981` 加工作区改动上重新检查旧报告中的五项问题。旧报告引用的文件数量和行号只描述当时的代码。

| 最初的问题 | 已经调整的真实路径 | 仍需关注 |
| --- | --- | --- |
| 执行目标随页面漂移 | [桌面和 Web 桥接回归](../../../src/environment-runtime/environmentRouting.test.tsx)覆盖 A 重连、A 等待时切 B、主动切 B 后提交和 A → B → A。连接切换不会替待发操作换设备 | 模拟设备验证不能代替 Windows、Mac、手机实机测试 |
| Chat 与外部 CLI 双向耦合 | [Chat](../../../src-tauri/src/chat/commands/external_reply.rs)负责回复准入、取消、部分输出保存、工具卡和终态。[适配器](../../../src-tauri/src/external_agents/run.rs)管理原生会话、进程和协议 | 适配器仍要访问 Chat 的上下文与交互服务，原生会话恢复需在各 CLI 上分别验证 |
| 宿主依赖桌面框架 | [宿主核心](../../../crates/kivio-host-core/src/lib.rs)独立编译。桌面和后台共用[恢复顺序](../../../src-tauri/src/host_startup.rs)、[任务执行](../../../crates/kivio-work/src/scheduled_tasks/execution.rs)和[会话仓库](../../../src-tauri/src/chat/repository.rs) | [独立服务](standalone-host.md)通过 Tokio 运行完整的 `kivio up`，由 CI 在 Linux 上验证无显示启动、Bot 执行和崩溃恢复。真实供应商及跨平台安装另行验收 |
| 网络超时后重复执行 | 创建和发送沿用持久受理记录。手动启动定时任务的[回执](../../../crates/kivio-remote/src/remote_web/server/receipts.rs)只记任务与运行编号，查询时取该次实际状态。[迁移接收端](../../../crates/kivio-work/src/peer_handoff/handoff.rs)在克隆和导入前按链接、迁移编号及请求摘要持久占位 | 同编号异参、权限变化、未确认迁移和旧版到达记录会拒绝重复导入。新编号属于新操作。任务回执未落盘或运行历史被清理后仍需在原设备核实 |
| 增量恢复仍做全量计算 | [会话索引](../../../crates/kivio-chat-core/src/storage/index.rs)随索引发布更新 ID 到位置的映射。[后端](../../../src-tauri/src/remote_web/backend.rs)只读取变更涉及的种类，唤醒时只加载祖先链。[HTTP 与 WebSocket](../../../crates/kivio-remote/src/remote_web/server.rs)共用恢复逻辑，读取错误不会被翻译成删除，集合级变更可回到完整快照 | 冷启动仍校验磁盘文件，重建索引需要扫描元数据。项目、集或 Bot 发生变化时仍可能读取该类目录。完整快照仍有全量成本 |

### 第二项与第三项的执行边界

以手机要求 Mac 上的 Bot B 执行编程任务为例。Mac 持有数据目录锁，Bot B 使用已经绑定的代理。手机切换页面不会改变这次发送的预留编号。各层按下表处理正常完成和中断。

| 场景 | 负责模块 | 验收条件 |
| --- | --- | --- |
| 内置代理或 CLI 开始回复 | [轮次状态](../../../crates/kivio-host-core/src/turns.rs)和[回复守卫](../../../src-tauri/src/chat/commands/reply_runtime.rs) | 运行编号与代次同时登记。退出只释放自己的资源，并行回复仍然有效 |
| CLI 尝试交付后断线 | [外部回复](../../../src-tauri/src/chat/commands/external_reply.rs) | 区分准备失败和可能已发送。中断时收集已产生的输出，落盘后发布终态。不能把已提交但清理失败的写入当成未执行 |
| CLI 在两轮之间提问或唤醒 | [后台回复](../../../src-tauri/src/chat/commands/background_reply.rs) | 核验原生会话身份。回答只能修改对应消息里的待处理工具卡。断线关闭旧卡，持久化失败上报失败 |
| 定时任务取消 | [任务执行](../../../crates/kivio-work/src/scheduled_tasks/execution.rs)、[停止入口](../../../src-tauri/src/chat/commands/interaction.rs)和[子任务登记](../../../src-tauri/src/chat/sub_agent/jobs.rs) | 延迟取消必须匹配原预留。转入后台的任务保留归属，嵌套任务继承父任务归属。用户明确停止整个对话仍按原范围处理 |
| 宿主失去目录锁 | [目录许可](../../../crates/kivio-host-core/src/ownership.rs)和[命令存储](../../../crates/kivio-host-core/src/shell.rs) | 原宿主不能继续写入命令、事件或回执。替代宿主能查到已受理但尚未确认结果的命令。正常退出会唤醒监视器 |
| 会话重启恢复 | [仓库宿主接口](../../../crates/kivio-chat-core/src/repository/host.rs) | 临时目录可验证首条创建事件、冲突、重开、索引与旧目标暂停。桌面负责退役原生会话和广播变更 |

**验证范围**　[独立重启测试](../../../crates/kivio-host-core/tests/host_restart.rs)在同一进程内释放目录锁并重开 SQLite。另有子进程强制退出测试。仓库和调度器测试可在没有 AppHandle 的情况下执行，二者仍由应用 crate 编译。窗口、审批交互、真实 CLI 进程适配、完整备份和部分删除路径仍使用应用服务。

```sh
cargo test --locked --manifest-path crates/kivio-host-core/Cargo.toml
cargo tree --locked --manifest-path crates/kivio-host-core/Cargo.toml --edges normal,build --prefix none
NO_PROXY=localhost,127.0.0.1,::1 no_proxy=localhost,127.0.0.1,::1 \
  cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib --jobs 6 -- --test-threads=3
npm run architecture:check
```

**本轮验证（macOS）**　独立宿主库 27 项单元测试和 1 项重启集成测试通过，依赖树未发现桌面框架。应用 Rust 库测试 4,108 项通过、68 项默认跳过，另用最终测试程序补跑其中 3 项 Node.js 和 Python 内核测试，均通过。首轮本地模拟模型测试返回 502，单独重跑可复现，上述命令只对测试进程设置本机地址绕过代理。非测试构建检查和 21 项架构检查通过。未覆盖 Windows 专属回放、Linux 整机部署和真实跨设备协作。

### 首次复核记录（核心库拆分前）

- 前端全量 433 个文件、4,222 项通过。包含两条分别从桌面与 Web 进入的定时任务及迁移命令分类测试。架构检查 20 项通过，无临时豁免。独立 TypeScript 检查、相关前端文件 ESLint 和 `git diff --check` 通过。
- Rust 定向测试第一批 289 项通过，单独运行下面的手动基准。第二批 `external_agents::run::tests::` 93 项通过。合计 382 项，子进程结果计入父测试。覆盖并发迁移、导入中断和重新打开存储、任务回执匹配、桌面客户端重启、会话索引更新与回环 HTTP/WS 恢复。Windows 专属的父消息落盘与 CLI 失败保留部分答复回放在 macOS 未编译，未计入通过数。
- 复现命令基于主仓根目录。下方只列本次实际进入测试的过滤范围。全套 Rust 测试、真实跨平台互控和无显示服务的 Linux 部署未执行。

```sh
cargo test --offline --manifest-path src-tauri/Cargo.toml --lib --locked --jobs 6 -- \
  kivio_link:: remote_web:: peer_handoff:: host_startup daemon_client_startup \
  settings::tests::settings_json_owner chat::runtime_state:: chat::commands::reply_runtime:: \
  chat::commands::reply:: chat::orchestration_queue:: chat::storage:: chat::repository:: \
  chat::commands::catalog:: scheduled_tasks:: --test-threads=3
cargo test --offline --manifest-path src-tauri/Cargo.toml --lib --locked --jobs 6 -- \
  external_agents::run::tests:: --test-threads=3
```

### 会话摘要读取基准

macOS 本地 Rust test profile，每格单独启动一个进程，预热 5 次，采样 30 次。对照组克隆已加载的索引、按更新时间排序、筛选指定 ID，再编码选中的摘要。新路径直接按位置取摘要并编码。两组使用相同内容的合成数据。下表每对数值均按“全量筛选 → 索引查找”排列，耗时为微秒。条数按代码实际需要访问的摘要数计算，不代表磁盘 I/O 次数。

| 历史条数 | 变更条数 | 访问摘要数 | 耗时中位数 µs | P95 µs | 两组摘要 JSON 字节数 | 峰值 RSS MiB |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 100 | 1 | 100 → 1 | 28.708 → 0.791 | 30.584 → 1.875 | 549 | 18.11 → 18.06 |
| 1,000 | 1 | 1,000 → 1 | 316.083 → 0.667 | 327.667 → 1.541 | 550 | 19.73 → 18.39 |
| 10,000 | 1 | 10,000 → 1 | 3,802.917 → 0.708 | 4,026.292 → 1.750 | 553 | 40.77 → 26.39 |
| 10,000 | 50 | 10,000 → 50 | 3,915.209 → 25.000 | 4,172.459 → 25.750 | 27,597 | 40.84 → 26.48 |

[基准源码](../../../crates/kivio-chat-core/src/storage/index.rs)只测已加载的索引选取与摘要编码。峰值包含进程、测试数据和索引构建。单次计时不含初次索引校验、索引发布、运行时信息合并、协议封装、传输与界面刷新。项目、集、Bot 的目录大小也没有纳入本次测量。无法据此推算端到端恢复加速倍数。

在 macOS 用 `cargo test --offline --manifest-path src-tauri/Cargo.toml --lib --locked --no-run` 输出的测试程序路径设置 `TEST_BIN`，逐组复现如下。

```sh
for pair in 100-1 1000-1 10000-1 10000-50; do
  for mode in sorted indexed; do
    KIVIO_HISTORY=${pair%-*} KIVIO_DIRTY=${pair#*-} KIVIO_LOOKUP=$mode \
      /usr/bin/time -l "$TEST_BIN" --ignored --nocapture --exact \
      chat::storage::index::selected_rows_tests::measure_summary_selection
  done
done
```

## 四处变化

| 操作 | 原有风险 | 现在由谁负责 |
| --- | --- | --- |
| 等待连接、上传附件、创建和发送 | 等候期间切机，后续步骤可能拿到新连接。两个宿主可以有相同的对话 ID | [视图](../../../src/api/environmentView.ts)保存环境 ID 和切换代次。[桌面桥接](../../../src/environment-runtime/activeEnvironmentBridge.ts)与 [Web 桥接](../../../src/api/remoteBridge.ts)校验连接和返回时的视图。同环境换路保留身份，A → B → A 使第一次 A 的待发操作失效 |
| 已有守护进程时打开桌面 | 加载服务就会恢复在途工作，客户端可能把仍在执行的任务标为中断 | [启动入口](../../../src-tauri/src/lib.rs)先检查[目录所有权](../../../crates/kivio-host-core/src/ownership.rs)。只有持锁后端装载定时任务与编排队列、做恢复和启动工作进程。复用窗口连接原宿主，探测失败则停止启动。失锁后拒绝继续写入任务与队列，触发退出 |
| 远程写命令丢回执 | 先查回执再执行，可能让两个并发请求都通过。响应消失时无法判断是否生效 | [HTTP 与 WebSocket 共用入口](../../../crates/kivio-remote/src/remote_web/server.rs)鉴权，[宿主受理逻辑](../../../crates/kivio-remote/src/remote_web/server/receipts.rs)在执行前向 [SQLite](../../../crates/kivio-host-core/src/shell.rs)申请唯一记录。重复请求查询原结果。客户端断开不会直接取消已接管的命令 |
| 在没有桌面的 Rust 程序里完成修复 | 文件和前台进程实现依赖应用模块，独立入口容易再写一份 | SDK 可选的 [coding](../../../crates/kivio-agent-sdk/src/coding/mod.rs) 提供文件读写、查找、编辑、差异和前台进程执行。[桌面文件适配](../../../crates/kivio-tools/src/native_tools/files.rs)与 [Shell 适配](../../../crates/kivio-tools/src/native_tools/shell.rs)提供工作区、授权、敏感路径排除、环境及输出策略。后台进程仍归宿主 |

复用桌面的启动信息不携带长期管理口令。Rust 通过本机 IPC 为指定回环请求生成一次性证明，宿主核对所有者、请求方法、地址和有效期。显式复制远程访问口令时，由本机 Rust 写入系统剪贴板。旧宿主若返回不兼容的凭据形式，桌面要求升级。应用数据目录下的私有凭据文件沿用既有约束。

## 断线后凭什么判断执行结果

一次操作可以有多条命令。每条有编号的远程写命令按宿主、授权来源与命令编号隔离。使用同一 DPoP 密钥续期时身份稳定。没有稳定密钥的普通会话按会话 ID 隔离。相同编号更换命令或参数会被拒绝。

| 故障发生的位置 | 能证实什么 | 客户端行为 |
| --- | --- | --- |
| 提交前切机 | 原命令尚未交付 | 停止该交互，在原环境保留草稿。发送中切机则保留待核实输入，不自动再发 |
| 已发出，响应丢失、截断或被代理网页替换 | [结果解析](../../../src/api/environmentContracts.ts)只接受宿主约定的 JSON 或二进制结果。HTTP 200 本身无法证明执行成功 | [环境会话](../../../src/environment-runtime/session.ts)在宿主声明 `commandStatusLookup` 时用原命令查询一次。查询信封 `kivio_command_status` 只读。旧端或无法确认时回原设备核实 |
| 创建已写入会话，回执未写入 | 能按宿主预留 ID 找到该会话 | 从会话仓库返回已有对象。沿用复用空白会话的行为，无法确认实际复用的对象时保持待确认 |
| 用户消息已落盘，回执未写入 | 能证明输入已保存，模型是否完成仍未知 | 告知用户回原对话确认，不再次调用模型。审批、外部命令等缺乏可靠结果时同样不自动执行 |
| 回执已写入 | 可按原命令核对是否受理 | 返回精简回执或从对话重建当前状态。其他请求推动的全局序号不能证明本次操作成功 |

[ThreadOutboxStore](../../../src/environment-runtime/threadOutbox.ts) 的有界查询重试目前只有独立测试覆盖。实际聊天发送入口没有使用它，不能承诺窗口关闭后会自动补查或补发。

**数据边界**　`command_admissions` 保存作用域摘要、参数摘要和必要的会话与消息 ID。精简回执按约一万条轮换，受理记录继续保留，防止过期命令重新执行。受理表会随命令数量增长，清理前需先确定可拒绝旧编号的协议。原始请求体、对话正文和凭据不写入新记录。会话存储与回执库分别提交，故障时允许结果待确认。重新手动提交的新编号代表新操作。窗口里的草稿与排队内容没有跨进程持久化保证。

## 多设备开发前的稳定性检查

**连接成功和列表可用是两个时刻。** 例如 Mac 已完成握手，但 Windows 上的窗口漏收第 7、8 条更新。这时第 9 条不能推进确认位置。客户端重新订阅，收到第 10 条对应的完整快照后通知界面重读会话和 Bot。即使之后没有人再发消息，界面也能恢复。

| 故障场景 | 负责模块与处理 | 回归测试 |
| --- | --- | --- |
| 多个入口同时启动、账号切换后旧设备列表才返回 | [环境目录](../../../src/environment-runtime/registry.ts)共享启动结果，允许失败重试。账号变化清理关联路由，保留手动配对，过期查询不能覆盖新目录 | [启动与账号切换](../../../src/environment-runtime/registryLifecycle.test.ts) |
| 网络离线、握手无应答、旧连接探测迟到 | [连接管理](../../../src/environment-runtime/supervisor.ts)取消失效尝试，[连接驱动](../../../src/environment-runtime/driver.ts)关闭超时或落选的连接，忽略过期探测 | [连接生命周期](../../../src/environment-runtime/connectionLifetime.test.ts) |
| 切机时请求仍在签名，同一设备重新配对 | [桥接](../../../src/environment-runtime/activeEnvironmentBridge.ts)按视图代次取消未提交操作。附件链接与签名请求归当前连接。重连时按原生监听编号重新分发事件 | [桌面与 Web 切换](../../../src/environment-runtime/environmentRouting.test.tsx) |
| 撤销配对后旧续期完成、桌面私有文件读写失败 | [凭据存储](../../../src/environment-runtime/clientStore.ts)串行更新同一文档，续期必须匹配原凭据。桌面读写失败保留原文件并报错，禁止降级到浏览器存储。Web 保留原有存储方式 | [授权与续期](../../../src/environment-runtime/dpopAndAuth.test.ts) |
| 订阅早于连接打开、消息序号跳跃、旧 HTTP 回包迟到 | [连接](../../../src/environment-runtime/session.ts)只保留最后一次待发列表订阅。[状态控制器](../../../src/environment-runtime/shellState.ts)验证后决定确认位置，连接按窗口合并发送。断开后取消旧请求，缺口期间等待完整快照 | [列表恢复](../../../src/environment-runtime/shellRecovery.test.ts)和[桥接联调](../../../src/environment-runtime/paritySeams.test.tsx) |
| 增量恢复误删会话、唤醒后缺少子会话 | [归并逻辑](../../../src/environment-runtime/shellReducer.ts)区分变更索引 `changes` 和行数据 `rows`。补齐祖先时保留同序号的实际唤醒事件 | [宿主消息格式](../../../src/environment-runtime/rustWireCompat.test.ts)和[恢复游标](../../../src/environment-runtime/resumeAndSession.test.ts) |

**范围限制**　凭据串行写入只覆盖同一客户端实例。多个独立窗口同时写同一份文件仍需验证。上述联调使用受控 HTTP、WebSocket 和桌面 IPC，不能证明真实网络、后台休眠或手机切换网络的表现。

## 验收与回退

- [切机回归](../../../src/environment-runtime/environmentRouting.test.tsx)测模拟双宿主、同 ID、换路、迟到响应和附件。结合真实输入组件与确认框测试检查草稿、队列和取消。
- [宿主集成测试](../../../src-tauri/src/remote_web/multi_device_tests.rs)使用临时目录、真实 SQLite、回环 HTTP 和 WebSocket、Tauri 测试运行时与受控业务后端。独立客户端进程两次接入，检查同一个运行中的定时任务和已领取的编排消息。断开发送测试检查并发提交和查询只有一次业务调用。
- [共享编程回放](../../../tests/fixtures/agent-sdk-consumer/tests/support/coding_replay.rs)给两个入口相同的模型动作，在临时 Rust 项目里运行失败用例、定位调用点、编辑、重新编译测试、保存和重开。真实磁盘和进程参与，模型使用确定性回放。独立消费端还测取消、歧义修改和越界路径。
- 出现兼容问题时暂停受影响的远程写入，保留原宿主和本地资料。切勿同时启动另一套恢复流程。降级前先核对未决命令并备份，旧端无法识别新的受理表。SDK 消费者可按需关闭 `coding`，桌面构建依赖该特性。

平台验收仍需真实桌面连续重开、Windows 与 macOS 互控、手机审批及真实模型测试。独立 SDK 仓库同步和发布单独进行。第三阶段再验证无显示服务的 Linux 部署、更多 CLI 委托及指名跨机 Bot 协作。

## 前一轮客户端回归验证

使用 `npm test -- --maxWorkers=3 --minWorkers=1 src/environment-runtime src/api/remoteBridge.test.ts src/settings/remote/KivioLinkEnvironmentsSection.test.tsx` 复核上述场景，12 个文件共 115 项通过。

在 `a29cf981` 加工作区改动上执行 `npm test -- --maxWorkers=3 --minWorkers=1`，433 个文件、4,220 项全部通过，包含上述 115 项。`npm run architecture:check` 的 20 项测试通过，无临时豁免。独立 TypeScript 检查 `tsc --noEmit`、相关文件 ESLint 和 `git diff --check` 通过。以下宿主与 SDK 数据来自前一次验证，本次客户端改动没有重跑 Rust。

## 第二阶段初次验证

macOS 工作区最初基于 `14004897`，期间主分支合入登录流程。下表的前端全量和宿主定向结果已在 `a29cf981` 加工作区改动上复核。子进程结果计入父测试，不重复累计。

| 范围 | 验证方式 | 结果 |
| --- | --- | --- |
| 前端 | `npm test -- --maxWorkers=3 --minWorkers=1` | 430 个文件，4,170 项通过，无未处理异常 |
| 桌面 Rust | 下方定向命令 | 299 项通过，3,881 项未选中。含两个新客户端进程依次接入、同编号并发、发送断线及桌面编程回放 |
| SDK | `cargo test --locked --manifest-path crates/kivio-agent-sdk/Cargo.toml --all-features --lib` | 300 项通过 |
| 独立消费端 | `cargo test --locked --manifest-path tests/fixtures/agent-sdk-consumer/Cargo.toml` | 197 项通过，含 5 项编程工具测试 |
| 边界与协议 | `npm run architecture:check`、`npm run typecheck`、相关文件 ESLint、`git diff --check` | 通过。协议生成检查在登录改动合入前执行，合入后复跑 TypeScript、架构检查和相关前端检查 |

```sh
cargo test --offline --manifest-path src-tauri/Cargo.toml --lib --locked --jobs 6 -- \
  kivio_link:: remote_web:: scheduled_tasks:: chat::orchestration_queue:: \
  native_tools:: coding_agent_repairs_cross_file_call daemon_client_startup \
  chat::repository:: --test-threads=3
```

复现子进程测试时，等本轮测试结束后再在同一输出目录启动下一次构建。并发重编译曾移走正在使用的测试程序，导致两项自启动测试找不到可执行文件。最后一轮两项均已通过。
