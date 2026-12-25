# Kivio Mobile PRD 01 · 架构与实施路线

2026-12-14 · 设计基线 · Kivio `cb228810` · [02 两款产品的功能与实现](02-reference-products.md) · [03 移动端设计](03-mobile-design.md)

> 本文保留设计时的基线。后续实现、兼容策略及验证入口见[主仓集成交接](04-integration-handoff.md)和 [Link 移动提醒配置](../../../crates/kivio-link-server/README.md)。

本文给产品、客户端、宿主和 Link 开发者共用。**现状**以桌面仓库 kivio-app/kivio 的基线源码为准。**目标**、阶段门槛和性能预算用于指导开发，尚未在原生 App 上验证。第二份文档回答功能取舍，第三份文档规定页面与交互。三份文档共用 M0 至 M3 的里程碑。

### 三份文档怎么用

| 要决定什么 | 从哪里看 | 开工时产出 |
|---|---|---|
| 哪些操作值得先支持 | [02 功能对照与验收场景](02-reference-products.md) | 以发起、跟进、回答、查结果四条路径确定首版范围 |
| 每个入口怎样操作 | [03 核心屏幕与原型脚本](03-mobile-design.md) | 先验证小屏、单手、中文输入、离线与同名设备，再分配页面实现 |
| 哪些改动必须先到宿主 | 本文第 3–6 节 | 能力声明、兼容样本、真机连接记录、失败场景及回退证据 |

**先交付 Android APK，随后交付 iOS。** M0 验证 Android 真机连接与原生能力，M1 交付第一份可独立安装的体验 APK，M2 补齐 Android 首版并交付可覆盖升级的 APK。随后用同一套业务逻辑完成 iOS 真机适配和签名安装，再按反馈安排 M3 增强。iOS 签名、TestFlight 和商店审核均不阻塞 APK。任何公开分发另行确认。

**先验证从手机到两台真实电脑的路径**，避免在尚未验证身份、原生签名和消息恢复时铺开所有页面。

## 1. 先交付哪条用户路径

用户离开 Mac 后，从手机首页打开 Windows 上的项目，在项目中选定 Codex 发起任务。手机锁屏，Windows 继续运行。用户又给 Mac 上的小 D 发一条消息。Windows 需要决定时，用户点通知直接回到原问题，看过 Diff 后答复。回到电脑时，桌面依然停留在离开前的页面，所有执行结果都能在原对话里找到。

| 产品决定 | 由此产生的约束 |
|---|---|
| 手机远程管理已有 Agent 和 Bot | 手机无本机执行环境，无 CLI、模型密钥、任务调度器或 Kivio Agent SDK 运行时。无可用宿主时只读缓存、保留草稿、引导连接 |
| 默认聚合全部已授权设备 | 首页、Bots、工作台、任务共用同一宿主目录。打开项目、Bot 或对话即确定执行设备。仅在创建没有归属的新实体且有多个合格宿主时询问归属 |
| 选定的代理驱动任务 | Bot 沿用自身配置，可触发现有编排。新项目对话从所属宿主提供的可用代理中选择。某代理不可用时解释原因，禁止静默替换 |
| 电脑负责工作，手机负责交互 | 锁屏、返回、系统杀进程与取消任务相互独立。宿主进程运行且设备保持唤醒才可持续执行。电脑休眠时不承诺远程唤醒 |
| 云端以后接入 | 未来运行 Bot C 的服务器按普通 Host 注册。Link 负责发现、授权协助、中继、可选通知，不持有 Agent、聊天正文或代码的业务副本 |

保留现有 Desktop 与 Remote Web 共用的 React 主应用和 Web Push。手机 App 独立安装、独立冷启动，连 B 不依赖 A 提供 HTML。主题、返回栈、草稿和通知权限归本机。桌面翻译、Lens、托盘、远程 SSH 管理、手机独立运行代理、多人共享及云主机供应均不进入首版。

## 2. 系统边界与现状核验

```text
iOS / Android 手机界面          Desktop / Remote Web 现有界面
原生导航、录音、通知、文件选择     Tauri IPC、浏览器事件、桌面偏好
           └────────────┬────────────┘
                  共享客户端逻辑
        目标寻址、授权流程、状态恢复、回执核对
                ┌───────┴────────┐
        Mac 的会话与游标      Windows 的会话与游标
           HTTPS / WSS 直连，或各自通过 Link 隧道
                ↓                ↓
         Mac Host             Windows Host
     Bot、Agent、收件箱      项目、CLI、文件、任务
```

桌面嵌入式本机调用可继续走 IPC。图中的连接均由客户端独立建立，宿主间已经授权的 Bot 协作另走宿主间链路，手机离开不影响回传。以 [领域定义](../../../CONTEXT.md)、[工程准则](../../engineering-standards.md) 和 [多设备工作台](../../design/kivio-platform/multi-device-workbench.md) 为准。

| 当前真实入口 | 可复用的部分 | 接入 App 前要补的部分 |
|---|---|---|
| [宿主生命周期](../../../src-tauri/src/host_lifecycle.rs)、[独立宿主](../../design/kivio-platform/standalone-host.md) | 桌面宿主与 `kivio up` 提供服务，由持锁实例运行和恢复工作 | 验证关闭窗口、进程退出、系统休眠、宿主重启四种状态，分别显示执行情况和最后连接时间 |
| [注册表](../../../src/environment-runtime/registry.ts)、[连接管理](../../../src/environment-runtime/supervisor.ts)、[线路](../../../src/environment-runtime/driver.ts) | 每环境管理连接、切换线路、恢复会话 | 注册表直接监听 window、document、storage、navigator。把网络、前后台、凭据变化移到平台适配层，手机没有 embedded primary |
| [目标命令](../../../src/environment-runtime/targetedCommand.ts)、[桌面桥](../../../src/environment-runtime/activeEnvironmentBridge.ts) | 检查环境身份与会话代次，已有 Bot、工作台的指定目标操作 | 目标命令有明确白名单，未覆盖所有聊天、任务和编程动作。为每个实际用例补齐类型和授权，不能暴露任意字符串调用给页面 |
| [设备签名](../../../src/environment-runtime/dpop.ts)、[凭据](../../../src/environment-runtime/clientStore.ts)、[授权](../../../src/environment-runtime/authorization.ts) | 复用签名输入、凭据生命周期、授权错误映射 | 当前 WebCrypto、IndexedDB、浏览器锁和桌面 IPC 无法原样用于原生端。引入原生签名和私有文件实现 |
| [目录流](../../../src/environment-runtime/shellState.ts)、[合并规则](../../../src/environment-runtime/shellReducer.ts)、[对话协议](../../../src/api/chatProtocol.ts) | 增量目录、版本和缺口恢复 | 聊天模块有模块级 runs、syncing、conversationRevisions。按环境与授权代次创建同步实例，防止两台电脑有同 ID 对话时互相覆盖 |
| [发送标记](../../../src/chat/pendingSends.ts)、[内存发件箱](../../../src/environment-runtime/threadOutbox.ts)、[宿主受理](../../../crates/kivio-remote/src/remote_web/server/receipts.rs) | 原命令查证、消息 ID 和服务端去重 | 标记只记录本地状态，内存队列的导出也不能证明有重启恢复。手机需要可崩溃恢复的发送记录和正式调用方 |
| [宿主收件箱](../../../src-tauri/src/chat/inbox.rs)、[网页推送](../../../crates/kivio-remote/src/remote_web/push/delivery.rs)、[Link 路由](../../../crates/kivio-link-server/src/routes.rs) | 事件去重、已读、浏览器投递、Link 活动摘要 | 这些入口没有实现原生 APNs / FCM 投递。新增服务端注册与推送链路，避免沿用浏览器订阅 |

### 技术选型与迁移顺序

采用 **React Native + Expo + TypeScript**，iOS / Android 共用手机界面。M0 先构建 Android。连接、消息队列、状态恢复、页面和导航意图共用。签名构建、私有存储、系统授权、推送注册、前后台事件、文件与录音、键盘和返回手势在平台边界适配。切换平台不改变设备归属或交付规则。WebView 套壳能沿用现有网页，仍需处理原生生命周期、消息恢复、导航和键盘，保留为已有 Web 访问方式即可。双原生工程会重复实现两套移动界面和联调流程，首版不选。

1. 以独立仓库 [kivio-mobile](https://github.com/kivio-app/kivio-mobile) 为 Expo 工程根目录，保留桌面仓库的[构建脚本](../../../package.json)。跨仓库共享契约与运行时采用锁定版本的依赖或可复现的生成产物，记录来源提交和更新方法。手机仓库单独克隆即可安装构建，不引用相邻目录的源码或绝对路径。M0 按 [Expo SDK 兼容表](https://docs.expo.dev/versions/latest/) 锁定稳定 SDK、RN、React、Node 与构建工具组合，记录设备最低系统和 CI 镜像。桌面项目现为 React 18，验证 Metro 与 Vite 各自只装载目标 React，禁止为迁移整体升级桌面 React。
2. 从 [环境契约](../../../src/api/environmentContracts.ts) 分离纯类型、响应解码和 Link 请求，移除共享包对 `environmentIpc` 的依赖。先以直连读取一个项目为纵向验证，Web 与手机共用同一实现后删除原副本。现有桌面导出可临时重导出，随调用迁移清除。
3. 沿“连接 → 目录 → 单条对话 → 写入核对 → 通知”逐段移动已验证的规则。共享包接收平台提供的生命周期、网络、私有存储、签名和授权请求实现。桌面与 Web 负责本机特性。原生模块持钥并执行需要凭据的请求，向 JS 暴露不透明会话引用和脱敏结果。禁止把 `window`、Tauri、React Native 或浏览器存储引入共享逻辑。
4. 将 [协议导出器](../../../src-tauri/build_support/export_chat_protocol.rs) 产出的 [聊天类型](../../../src/generated/chatProtocol.ts) 和同步 schema 作为单一契约。当前 `src/api/chatProtocol.ts` 通过 [Vite 虚拟模块](../../../vite.config.ts) 引入校验器。M0 从同一 schema 生成 Metro 可静态导入的校验器，用合法、损坏、跨版本样本在两端逐条比对判定结果。两端构建先引用同一产物，迁移生成路径时同步切换检查器和消费端。Bot、任务、设备等目前还有手写契约，逐个增加真实响应样本和运行时解码，禁止把全部 RPC 宣称为已生成。
5. 每一段都保留现有桌面/Web 测试并增加同样输入下的手机结果断言。只有出现第二个真实消费者才抽取其余业务模块。原生接口采用 [Expo 本地模块](https://docs.expo.dev/modules/get-started/)，用[开发构建](https://docs.expo.dev/develop/development-builds/introduction/)验证，不把 Expo Go 跑通作为交付依据。

## 3. 首次连接、身份与失效

### 3.1 两条独立接入路径

**默认走 Kivio Link。** 手机读取服务端登录能力，使用 [现有设备授权流程](../../../src/settings/remote/KivioLinkSignIn.tsx)。从 Link 的 `/oauth/device` 取得用户码与轮询间隔，系统浏览器完成 Google 或 GitHub 登录，手机按间隔访问 Link 的 `/oauth/token`，处理待批准、减速、过期和取消。自托管密码登录只随服务端能力显示。M0 核实移动 client ID、授权有效期和后台切回。若后续采用原生授权码回跳，按 [RFC 8252](https://www.rfc-editor.org/rfc/rfc8252.html) 使用外部浏览器和 PKCE，禁止嵌入服务端密钥。

登录后读取 `GET /api/v1/environments`，对每台已启用宿主单独调用 `POST /api/v1/environments/{id}/connect`，按返回端点和设备证明完成宿主授权。账号登录、设备授权与宿主在线分别判断。遇到需要确认的新设备，展示原宿主的验证要求。列表请求失败、重复 ID 或缺字段时保留上次目录并提示陈旧，只有完整合法的列表才能移除 Link 路线。独立直连授权不跟随 Link 退出失效。

**无账号直连。** 扫描宿主二维码或手填可信 HTTPS 地址及五分钟配对码。先确认来源、协议、目标环境与用户所见相符，再通过宿主 `/oauth/token` 携带 ES256 DPoP 证明交换授权。禁止把一个地址的配对码转发到另一个来源。链接参数、二维码内容、票据不进日志和最近访问。直连走宿主续期，Link 授权按 Link 流程续期。禁止把两种凭据相互替用。

**现实限制。** [当前宿主](../../../crates/kivio-remote/src/remote_web/server.rs)默认提供回环 HTTP，开放 LAN 也不会自动获得可信证书。首版优先 Link 和已配置可信 HTTPS 的直连。识别到普通 HTTP 二维码时说明原因并引导 Link 或配置安全入口，不在原生端降级到浏览器 Cookie、全局放开明文或忽略证书错误。若要裸局域网开箱配对，需先增加经过验证的加密握手或可信端点供应，独立评审后交付。此限制不改变现有 Remote Web。

### 3.2 连接与目标约束

- 本地按账号或独立配对授权分区，业务地址为 `(environmentId, entityType, localId)`。提交时固定授权身份、地址、原始参数和命令 ID。路由地址、标签、仓库 URL、同名目录均不能作为身份。沿同一已验证授权重连可更新会话代次，旧回调不能更新新视图。
- 每个环境独立经历连接、可用、重连、离线或授权受阻。先呈现已连接宿主，慢设备不阻塞首页。连接成功后核对 descriptor、目标 ID、WS hello 和有效授权。授权范围缩减立即重算能力。单设备隐藏设备标识，多设备用设备类型图标，点击查看名称。
- 线路只在同一已验证宿主内切换，保留 `/t/` 等中继路径前缀。只尝试受信任、已授权的候选端点，不向未经核验的直连地址传递 Link 凭据。直接针对 B 的任务无需 A 在线。A 发起的跨机委派仍由 A 和 B 各自恢复。
- 区分暂时断开、删除本地连接、退出 Link、宿主撤销手机。删除或退出先冻结对应写入、撤通知映射、释放订阅，清除该授权的凭据及缓存。撤销未获服务端确认要显示“本机已移除，远端未确认”。丢失手机时需从原宿主或 Link 管理端撤销相应授权。仅退出账号不能替用户解除全部独立配对。离线客户端无法保证即时抹除，重联发现撤权后必须清除。
- [私有凭据规范](../../engineering-standards.md#严禁使用系统钥匙串存储凭据)同样适用于手机。原生层在应用私有数据目录分区保存独立 JSON，目录 `0700`、文件 `0600`，串行更新、同目录临时文件、fsync、原子替换并检查错误。禁止系统钥匙串、[Expo SecureStore](https://docs.expo.dev/versions/latest/sdk/securestore/)、业务 SQLite、普通偏好、前端快照、崩溃报告或调试网络记录持有密钥与 Token。iOS 每次替换后重新检查[备份排除](https://developer.apple.com/documentation/foundation/urlresourcekey/isexcludedfrombackupkey)，Android 用[不备份目录](https://developer.android.com/identity/data/autobackup)。验证换机、还原及推送 SDK 自存储行为。换机重新授权，不能带走旧身份。

**Link 的信任边界。** [较早的研究](../../research/multi-device-and-kivio-link-2026-12-12.md)中仅由服务发现设备的假设不适用于全部链路。[宿主代码](../../../crates/kivio-remote/src/kivio_link/tunnel.rs)与[中继实现](../../../crates/kivio-link-server/src/tunnel_hub.rs)支持多路复用反向隧道。使用 `/t/{environment_id}/…` 时 HTTP 和 WebSocket 数据经过 Link。产品说明应告知用户所用路径，不能承诺中继永不接触内容或已实现端到端加密。运维端禁止记录请求正文、鉴权头、WS 查询票据和签名文件 URL。

## 4. 一次会话如何恢复

### 4.1 协议与版本

| 顺序 | 当前接口 | 客户端约束 |
|---|---|---|
| 1 | `GET /api/v1/descriptor`、[能力声明](../../../crates/kivio-remote/src/kivio_link/environment.rs) | 核对 environmentId、protocolVersion、serverVersion、capabilities，服务器版本号仅用于诊断 |
| 2 | `POST /api/v1/auth/ws-ticket` → `/ws/v1` → hello | 每次建连取新票据。核对身份和版本，再开始订阅。沿用 [session](../../../src/environment-runtime/session.ts) 的心跳、ACK 窗口、分块和迟到鉴权响应隔离 |
| 3 | `subscribe_shell` 或 `GET /api/v1/shell?resumeFrom=…` | 每台独立维护已应用的 sequence 与目录快照。缺口请求补齐，无法续传只重建本宿主。ACK 前先应用相应目录变化 |
| 4 | `POST /api/v1/rpc`，`{cmd,args,commandId?}` | 读写复用一个请求器。校验 JSON 或约定二进制响应。代理返回的 HTML 200 不算成功。拒绝跨来源重定向 |
| 5 | `chat_get_conversation_window`、`chat_protocol`、`chat_sync_state` | 先挂监听再加载当前窗口，缓冲加载期间事件。按 revision 及每个 runId 的 lastSeq 去重。缺口用历史游标、运行游标取补丁或快照，缺失的运行回源复核 |
| 6 | `device_notifications`、`device_pending_interactions`、`device-notifications-changed` | 重连刷新未处理状态，点击定位原实体。shell 目录、模型流和收件箱各有进度，不共用游标 |

当前宿主协议与聊天协议均为 1，分别检查。目录裁剪、未加载旧对话和暂时的读取失败都不能判为删除。仅持久化已连同快照成功提交的游标，启动发现本地版本损坏即重取对应投影，保留未决操作。App 切到后台可以丢失 socket，回到前台重新核对授权、连接、目录、打开的对话、未决写入和通知。其他宿主并行推进，后台不靠定时心跳保活。

新增能力按宿主独立协商。未知可选字段忽略，缺能力默认关闭相关操作。协议主版本不兼容时只隔离该宿主，提示升级哪一端，保留草稿。旧版缺 `commandReceipts` 或 `commandStatusLookup` 时手机仅开放可验证的读取。对停止、终端等新行为必须先由宿主声明明确能力，再允许新版 App 发送，不能依赖旧端忽略新参数。至少测试当前与上一支持版本，以及未知高版本。

### 4.2 写入、断网与竞争

同一条发送要能回答“交到哪台机器”“机器收到了吗”“模型做完了吗”。后两项分开显示。

| 本地状态 | 行为与恢复 |
|---|---|
| 草稿 | 按设备和话题保存，不触发发送。M1 离线点击保留草稿并明确未发出 |
| 已排队、确定未出站 | M2 仅限既有话题且用户已点发送的普通文本。短断网后前台按话题顺序续交。建议初值 60 秒，须同进程、同授权、同目标和相同对话基线，无新问题或冲突。重启、过期、上下文变化或前项未决时暂停，允许看内容、确认或取消 |
| 已开始提交 | 发出网络请求前，先原子保存原命令、不可变参数、身份引用、commandId、用户消息 ID、提交时间与状态。保存失败不发。崩溃后即便不能证明字节已出站也只核对回执 |
| 结果待确认 | 超时、断线、损坏响应、身份变化时，原身份恢复后用 `kivio_command_status` 查原 `{cmd,args,commandId}`。有界退避查证，未找到、409、回执过期或查证失败时保持待确认，允许回原对话查记录。不得生成新 ID 自动再做 |
| 已受理 / 明确拒绝 | 用原消息 ID、创建 ID 或任务 runId 对账。已受理从宿主取最新执行状态。明确拒绝展示原因，修改内容重新提交属于新意图 |
| 执行结束 | 依宿主运行记录呈现完成、失败、取消或中断。用户读过通知不改变任务状态 |

[宿主回执](../../../crates/kivio-remote/src/remote_web/server/receipts.rs)按宿主、证明密钥指纹或会话来源以及命令编号寻址，另校验命令与参数摘要。新配对或凭据轮换改变了来源身份时，不可假定旧编号仍能去重。聊天发送用 `msg_<UUID>` 格式的 `userMessageId`。新建对话与首条消息分两步，只有确认创建 ID 才继续，创建未确认时不重复建。消息入库只能证明保存，不能据此伪造模型回复。回执不会为每个命令保存完整响应，任务立即运行可通过任务和运行编号复核。没有可靠核对方式的写操作只能在线主动提交一次。

M1 起保留进程重启后的未决核对记录。普通消息内容和附件草稿使用应用私有、排除备份的本地存储，与凭据分开。只存查证需要的最少参数，禁止保存回答密码、临时授权或签名 URL 等敏感载荷。含此类输入的交互只在线处理，恢复后查询原交互是否仍未解决。正常完成后删除查证正文，缓存可按空间回收，未决项和草稿不得静默淘汰。清理授权时同步清理对应正文。

### 4.3 各类操作的交付边界

| 操作 | 复用与增量 |
|---|---|
| 聊天、Bot | `chat_create_conversation`、`chat_send_message`、`bots_open_home_chat`、`bots_create_topic_chat` 走[宿主白名单](../../../src-tauri/src/remote_web/backend.rs)。Bot 主话题和子话题分别寻址。导入对话保留[原 CLI 和目录](../../adr/0001-imported-cli-conversations-stay-on-their-cli.md)，项目与集尊重[手动顺序](../../adr/0004-sidebar-group-order-is-manual.md) |
| 中断与答复 | [当前停止](../../../src-tauri/src/chat/commands/interaction.rs)按 conversationId、scope 处理。**M1 必补**宿主在取消临界区原子核对期望轮次标识，旧轮请求不能终止新轮。新增能力位和独立受保护入口或等价的严格协议。答复按 interactionId 校验原问题，旧请求已处理即刷新。中断、审批、提问均不离线补发 |
| 任务与协作 | M1 读取 `scheduled_tasks_snapshot`、`automation_list` 和可读运行记录。M2 按能力开放定时任务控制、`scheduled_task_run_now`、`automation_run` 及已有编排的控制操作。拒绝或超时按原任务核对，手机不自建调度器。跨机任务由宿主送达并回原话题，手机不充当转发进程 |
| 文件、Diff、终端 | M2 读取 `dock_fs_list`、`dock_fs_read`、`dock_git_diff` 等已有接口，先查 `dock_capabilities`。现有 [PTY](../../../src-tauri/src/dock/terminal.rs)按所有者和工作目录隔离，[远程开发操作](../../../src-tauri/src/remote_web/backend/development.rs)另验授权。手机不能拿桌面 sessionId 直接读取。M2 展示已授权的工具输出，若读现存终端需新增宿主授权的只读输出投影，带游标与截断标识，不可借读取创建进程。M3 再做键盘输入、尺寸调整等交互，按键绝不重放 |
| 附件和语音 | M2 用原生选择器把内容复制到私有草稿，按目标授权上传，确认返回的宿主附件引用再发消息。当前 [粘贴附件](../../../src-tauri/src/chat/commands/attachments.rs)支持 Base64，HTTP RPC 上限 16 MiB，编码和封装占额外空间，中继可能更低。按编码后体积和链路限制预检，超限引导压缩或更换文件。语音优先转成可编辑草稿，权限被拒可打字。音频、上传、附件消息均不自动离线续发 |

## 5. 原生推送是一条独立交付链

M1 先完成应用内收件箱、未读、待处理、冷启动定位和桌面已答后的状态消除。M2 在此基础上新增原生推送。

1. 用户主动启用通知后，手机取得平台推送令牌，使用已登录且获授权的 Link 连接注册该安装实例与可通知的宿主。注册、更新、撤销、失效处理由 Link 管理。令牌变化替换旧映射，服务端签名密钥仅在投递端持有。部署自建 Link 未配置推送或仅独立直连时，明确提供前台收件箱和重连补读，不承诺锁屏通知。
2. 宿主在同一事务保存收件箱事件和待投递引用。若跨存储无法原子提交，用持久游标从收件箱补扫，验证在两次写入之间重启不会漏掉事件。需补专用事件投递接口与去重机制，不能仅靠覆盖式的 `/api/v1/activity` 汇总。沿用宿主证明与授权校验，投递前复核已读、已解决、已撤权和有效期。事件以安装实例、环境、收件箱事件编号去重。推送服务通过 [APNs / FCM](https://docs.expo.dev/push-notifications/sending-notifications-custom/)投递，失败有界重试，永久失效移除映射。
3. 推送只含通用事件分类与不透明定位引用，不含正文、代码、路径、动作命令或令牌。点击等待本地身份和路由恢复，再回源核对宿主、话题和事件。目标离线显示上次同步时间，可稍后重试。已经处理就显示最新结果，禁止从旧通知直接批准。重复点击只开一次，正在看的同一事件不再弹窗。
4. 推送仅提醒，不能承担唯一交付、权限同步或执行唤醒。漏推、乱序、重复、禁推都从宿主收件箱恢复。默认优先用户提问和失败，完成提醒可配置，持续进度不逐条推送。

| 平台 | 首版需测的限制 |
|---|---|
| iOS | 访问局域网前说明[本地网络用途](https://developer.apple.com/documentation/BundleResources/Information-Property-List/NSLocalNetworkUsageDescription)，拒绝后仍可走可用的公网 Link。Apple [后台通知不保证送达](https://developer.apple.com/documentation/usernotifications/pushing-background-updates-to-your-app)，不能依赖静默推送补交消息 |
| Android | Android 13 起按[通知运行时权限](https://developer.android.com/develop/ui/compose/notifications/notification-permission)处理拒绝。针对 Android 17 及以上的应用在相应系统上按[本地网络要求](https://developer.android.com/privacy-and-security/local-network-permission)处理直连授权。[FCM 依赖 Google Play 服务](https://firebase.google.com/docs/android/android-play-services)，无服务设备需验证收件箱可用并准确告知推送限制。厂商通道另行评估 |
| 两端 | 仅在扫码、录音或发送附件时申请所需权限。验证锁屏、切后台、系统回收、用户强停、换网、时钟偏差、低电量与通知令牌轮换。不要把开发客户端收到测试通知当成发布签名可用 |

### Android 推送的两项先决条件

1. **先核对 SDK 自己写了什么。** [Firebase Android SDK 的 Store.java](https://github.com/firebase/firebase-android-sdk/blob/3f01b025b5b651d084902c96168fea89bdb0f50d/firebase-messaging/src/main/java/com/google/firebase/messaging/Store.java#L99-L109) 把注册令牌写入私有 SharedPreferences。按仓库凭据规则，不能靠把同一令牌再写一份私有 JSON 解决。M0 先锁定实际依赖版，在全新安装、请求通知权限前后、轮换、退出以及还原备份后检查写入位置，报告只留路径、权限与结果。默认构建不引入会提前自初始化的违规 SDK。若选定实现仍不合规，先保持该通道关闭，重新选型或单独提出规范变更。Android 后台推送仍算未通过，不能拿前台通知代替验收。
2. **再确认手机能收到。** [FCM 客户端要求](https://firebase.google.com/docs/cloud-messaging/android/client)限制了设备环境。M2 至少各测一台支持 Google 服务和一台无对应服务的设备。用户拒绝通知、服务不可用和注册失败分别给出原因。收件箱在回到前台时按原宿主补读，不显示虚假的“已开启”。其他厂商通道按目标设备另行评估，不影响发送和查看工作。

## 6. 交付与验收计划

| 阶段 | 依赖、负责人和工作顺序 | 进入下一阶段的证据 |
|---|---|---|
| M0 技术验证 | 客户端搭建 Expo Android 开发构建与纯 TS 边界。宿主确认 HTTPS 入口、版本协商和轮次中断缺口。Link 核实移动登录、隧道和推送服务所有权 | Android 真机读到两台隔离宿主的真实项目。至少一次 Link 蜂窝访问和一次可信直连。形成版本锁、脱敏握手样本、授权撤销与备份检查结果。阻塞项只暂停依赖该能力的工作，其他路径继续验证 |
| M1 最小可用闭环，内部使用 | 先让单宿主对话可恢复，再并入所有授权宿主。宿主与客户端共同补条件中断、待答核验、回执持久化。四个入口可走通，任务只读，通知可定位 | 交付已签名的 Android 体验 APK。手机创建对话并发送，桌面看到同一消息。手机锁屏后宿主继续运行，恢复查看结果。双机同 ID、并发答复、断线和进程重启通过下表。原桌面与 Web 无回归 |
| M2 首版功能补齐 | 在 M1 上接入普通文本短断排队、任务操作、编程只读视图、附件语音。推送服务与客户端并行联调 | 交付 Android Release APK，验证覆盖升级、外网、弱网、撤销、旧版兼容及无推送降级。承诺 Android 锁屏通知前须通过凭据检查和真实通道投递。任何通道未通过都要标明阻塞项，调整首版承诺须单独确认 |
| iOS 适配与交付 | Android 首版之后，复用 M0–M2 业务能力，补齐 iOS 平台模块、权限与 Xcode 签名 | iPhone 真机重跑同一套连接、对话、重连、通知及操作用例，验证 APNs 和安装升级。具备签名条件后交付可安装构建，TestFlight 上传另行授权 |
| M3 增强 | 依据首版数据安排交互终端、更多编程操作、实时活动、小组件、平板、Bot 群组等 | 分能力发布与关闭，不能改变既有项目、Bot 和任务的归属 |

### APK 交付清单

- M1 提供已签名、内含 JS 和资源的[独立 APK](https://docs.expo.dev/build-reference/apk/)。停止 Metro，断开 USB，在没有 Expo Go 的 Android 手机上全新安装、冷启动、通过 Link 连接电脑、发送消息并查看结果。开发服务器可关闭，工作所在的 Kivio Host 仍须在线。
- M2 用与 M1 一致的应用 ID 和签名身份、递增的 versionCode 验证覆盖升级，检查已配对设备、草稿和未决命令。交付签名材料不得进入源码、日志或安装包。商店所需 AAB 另行生成，不能代替 APK。
- 每次附 APK 路径、版本、SHA-256、可复现构建命令、安装步骤及实测结果。没有真机时先交付可用构建并说明模拟器覆盖范围，真机检查保留为待验收。

### 首批实现的先后关系

以下切片均从用户动作走到真实宿主。功能用例编号见 [02 第 8 节](02-reference-products.md)，页面和样例见 [03 第 3 节](03-mobile-design.md)。可独立演示并能安全回退后再扩大范围。

| 顺序 | 先做通的动作 | 依赖与最小演示 | 对应用例 |
|---|---|---|---|
| 1 · M0 | 登录和直接配对 | 一台 Mac 加一台 Windows，Android 手机读到两个同名项目。轮换线路，关闭 A 后 B 仍可用。同期评审首页与提问原型 | M0-01、A1、A5 |
| 2 · M1 | 找到并继续工作 | 用真实项目开新对话、向已有 Bot 提问。先验证可恢复的写入与流式结果，再把同一逻辑接入四个入口 | M1-01、M1-03、A2、A4 |
| 3 · M1 | 回答或停止 | 宿主先上线按轮次停止和能力声明。手机版接入原问题与原轮次。跨设备协作先走既有 Bot 对话，只读核对最终消息和任务记录 | M1-02、M1-04 至 M1-06、A3 |
| 4 · M2 | 离开电脑后完成一次工作 | 短断续发依赖第 2 步。文件和语音可并行完成。任务写入依赖原运行核对。通知网关可在第 1 步后验证，最终接入第 3 步的同一导航入口 | M2-01 至 M2-03、A6、A7 |

**第一轮合并应能复现的场景**　手机不启动本机 Agent，读取 A 和 B 各自的目录。A 撤销授权后，A 的缓存与写入入口消失，B 仍能打开。保留同一组协议样本在桌面、Web 和手机上的对照结果。单纯工程能启动、静态假数据列表可见均不足以通过。

### 必测故障与通过标准

| 用例 | 故障注入与判据 |
|---|---|
| A1 归属 | A、B 使用相同项目名和相同本地话题 ID。向 A 发送后立即打开 B，并让 A 换线路。B 收到的误投为 0，A 回复不写入 B。关闭 A 后冷启动仍能访问独立授权的 B |
| A2 交付 | 分别在提交前、请求发出后、宿主落库后响应前、收到响应后杀进程。检查宿主消息和真实运行次数。每个用户意图最多一次副作用，不确定时显示待确认，不把 0 次伪报成功 |
| A3 并发 | 手机点停止后延迟请求，电脑完成上一轮并启动下一轮。新轮继续。电脑已回答的问题，旧手机通知不能再次作答。服务端明确拒绝旧标识 |
| A4 同步 | 丢帧、重放、乱序、裁剪目录、宿主重启和游标失效。最终对话内容、任务状态与宿主一致，未加载行不消失。单台损坏不触发所有设备全量刷新 |
| A5 凭据 | 换账号、解绑 Link、独立直连撤权、换机恢复。仅授权仍有效的分区可用。检查数据目录权限、备份、日志、抓取的错误报告与业务库，不出现凭据 |
| A6 推送 | 开启、拒绝、重复投递、冷启动、错账号、宿主离线、令牌失效。通知无法触发写入，所有未处理事件回前台可补读。前台已读能同步到另一端 |
| A7 资源 | 每宿主分别构造 100、1,000、10,000 条历史，单次变化 1 与 50 条。记录冷启动、热恢复到可操作、传输字节、峰值内存和宿主读取行数。固定设备及网络档位各测 30 次，报告 P50/P95。建议首版预算为可用缓存首屏 P95 ≤ 1 秒，稳定局域网单条变化热恢复 P95 ≤ 3 秒，M0 实测校准 |

现有回归基线按 [package.json](../../../package.json) 与[双宿主测试说明](../../design/kivio-platform/environments.md)执行。修改协议时先执行 `npm run protocol:generate`，检查生成差异。以下是实施阶段验证计划，本轮没有执行构建。

```sh
npm run architecture:check
npm run typecheck
npm test -- src/environment-runtime src/api/chatProtocol.test.ts
npm run build:host
npm run test:host -- src-tauri/target/host/kivio --browser
```

手机工程先建立类型检查、契约样本回放和 Android APK 构建验证，iOS 适配时接入对应真机流水线。复用[隔离宿主](../../../scripts/test-standalone-host.mjs)与[双宿主脚本](../../../scripts/test-host-browser.mjs)的数据准备，手机尺寸浏览器无法覆盖原生进程回收、系统推送或原生签名。验收保存客户端构建号、宿主版本、设备型号、网络路径及脱敏命令关联记录，明确模拟模型与真实代理各自覆盖范围。

**上线与回退。** 宿主先发布向后兼容的能力声明和校验，客户端按能力逐步开启。首批限内部签名构建，先测当前与旧端交叉组合。误投、重复执行、越权、凭据泄露任一出现即阻断推广。按问题停用相关写入、自动续交或原生推送，保留只读、草稿与原授权下的未决核对，不重新执行。数据结构升级先支持读取旧记录，回退不认识的新记录保持冻结。诊断只统计阶段时延、错误类别和匿名计数，禁止采集对话内容和凭据。

## 7. 首版分发前的独立验证

以下检查按各平台上架计划执行，内部 APK 交付不依赖商店提审。以下是产品风险检查，最终适用条款由商店评审决定。实现前和送审前各复核一次。

| 时点 | 需要验证的决定 | 可交付的证据 |
| --- | --- | --- |
| iOS 选择登录方式 | 现有 [Kivio Link](../../design/kivio-platform/environments.md) 支持 Google 和 GitHub。若用于建立或登录主要账号，按 [Apple 4.8](https://developer.apple.com/app-store/review/guidelines/#login-services) 核对例外，未满足例外则提供符合隐私要求的等价选项。单独的主机配对不能自动证明登录合规 | 登录方式与账号关联表，覆盖同一邮箱、隐藏邮箱、已有设备和撤销。不得仅按邮箱猜测合并账号 |
| iOS 确定应用边界 | 按 [Apple 2.5.2 与 4.2.7](https://developer.apple.com/app-store/review/guidelines/) 核对远程桌面镜像和下载可执行代码的边界。本方案在手机上渲染结构化消息、文件差异和任务状态，程序由宿主执行。首版不镜像屏幕，不从配对电脑加载可替换 App 功能的脚本包 | 用一次真实操作录屏和协议图说明计算发生在哪里、经公网传送什么、哪些界面随安装包交付。未来若引入远程控制屏幕或动态 UI 包，单独重审 |
| M1 准备隔离环境 | 准备可重置的演示宿主、样例仓库、确定性测试代理和只读示例任务。与开发机及用户账号隔离，禁用真实外部副作用。模拟数据明示，审核路径和生产走同一套鉴权与回执 | 全新安装从登录到发送、收结果、看文件差异的步骤。每轮重置后均使用同一组样例数据，不用开发者在另一时区手工点同意 |
| 各平台提审前 | [Apple 2.1](https://developer.apple.com/app-store/review/guidelines/#app-completeness) 要求评审能实际进入完整功能。[Google Play 审核访问说明](https://support.google.com/googleplay/android-developer/answer/15748846?hl=en-EN) 要求可重复使用、地域无关的访问方式。五分钟一次性配对码不适合作为唯一资料 | 另一个人从外网连续完成两次全新安装。通过商店受限字段提供演示账号或入口和英文步骤，动态配对凭证由隔离环境按次产生。文档、日志、安装包内均无可用凭据。提交时附测试过的版本、数据收集说明和回收演示授权的办法 |
