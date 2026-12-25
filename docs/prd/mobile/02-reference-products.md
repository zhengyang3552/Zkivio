# Kivio Mobile PRD 02 · 手机能做什么，任务交给谁

**2026-12-14 · 竞品调研与功能范围提案**　[01 架构与路线](01-architecture.md) · [03 界面与交互](03-mobile-design.md)

手机上最重要的三件事是**找对执行者、交代完就能离开、回来接得上**。用户可以在手机上发起新工作，也可以继续电脑上的对话。Kivio Agent 与外部 CLI 在所属电脑执行。Bot 保留自己的设备、身份、记忆和已设定的代理。云端执行节点留作后续，首版手机不安装代理、不承担定时执行。

推荐用 Orca 的 Bot 和事项组织工作，用 T3 Code 的对话与恢复机制接续开发。首页只汇集摘要，具体操作回到原话题。高频场景按以下路径落地。

| 用户拿起手机的原因 | 最短路径 | 离开时应知道什么 |
| --- | --- | --- |
| 有人等我回答 | 通知或首页 → 原问题 → 选项或自己输入 | 哪个请求已回答，还有没有别的问题 |
| 想安排新工作 | Bots → 指定 Bot → 发送，或工作台 → 项目 → 新建对话 | 谁收到了、在哪台机器执行、是否仍在待发 |
| 想看代码改得如何 | 工作台 → 对话 → 本轮变更 → 文件差异 → 返回对话 | 哪一轮改了哪些文件，能否继续追问 |
| 想知道日报为什么没来 | 任务 → 本次运行 → 结果或失败环节 → 来源话题 | 按时触发、执行完成、结果送达分别有没有发生 |

## 1. 调研依据与适用边界

| 证据 | T3 Code | Orca |
| --- | --- | --- |
| 发行渠道 | [App Store](https://apps.apple.com/gb/app/t3-code-remote-claude-more/id6787819824) · [Google Play](https://play.google.com/store/apps/details?id=com.t3tools.t3code) | [App Store](https://apps.apple.com/us/app/orca-ide/id6766130217) · [Google Play](https://play.google.com/store/apps/details?id=dev.orca.app) |
| 产品文档 | [远程访问](https://t3.codes/docs/remote-access) · [移动通知](https://t3.codes/docs/mobile-notifications) | [手机伴侣](https://orca.dev/docs/mobile) · [Bot](https://orca.dev/docs/bots) |
| 固定源码 | [pingdotgg/t3code · 3f8d8df](https://github.com/pingdotgg/t3code/tree/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile) | [stablyai/orca · 0736d95](https://github.com/stablyai/orca/tree/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile) |

下文区分商店发行记录、文档描述、源码路径和 Kivio 拟定需求。本次未安装竞品、未在真机复现，源码不保证已覆盖商店全部渠道。Orca 将移动端标为 Beta，有些操作要求手机和宿主同时升级。实验功能、平台差异及文档与实现的差异单独注明。

- T3 Code 的 [iOS 2.4 更新记录](https://apps.apple.com/gb/app/t3-code-remote-claude-more/id6787819824)列出本地开发预览、Issues、工作流运行监控、回答工作流问题和回复批注。[2.5 的记录](https://apps.apple.com/us/app/t3-code-remote-claude-more/id6787819824)则集中在长对话回看、网络切换、上传恢复、离线续写和语音转录失败恢复。首版测试应包含**跨时段继续工作**。
- Orca 的 [iPhone 发行页](https://apps.apple.com/us/app/orca-ide/id6766130217)突出远程终端和多工作树。[Android 发行页](https://play.google.com/store/apps/details?id=dev.orca.app)提及聊天、审批卡与附件预览。下文对 Bot 群组等细节另引用仓库，避免从商店介绍推断两端完全一致。
- 两者都用了 Expo 与 React Native。[T3 依赖](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/package.json#L74-L128)直接引入共享客户端运行时。[Orca 工程](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/package.json)另有从授权宿主取回部分 Web 资源、校验清单和资源哈希的[交付路径](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/transport/web-bundle/mobile-web-bundle-fetch.ts#L81-L110)。Kivio 首版以随 App 交付的界面和版本化数据协议为边界，保留现有 Remote Web，避免让某台电脑的在线状态决定手机能否打开另一台电脑。

## 2. 从首次连接到跨设备工作

### 2.1 首次连接与重新连接

**T3 Code**　电脑开启 Connect 或通过无头服务接入。手机登录同一账号可自动发现设备，也可以独立配对。每台机器有自己的可用线路。Android 按保存顺序尝试。经 Connect 学到的局域网线路可能仍依赖 Connect 鉴权，独立配对才提供独立授权。对经常离线的电脑，移动端在还有其他机器连接时不必等它。手册中的跨机负载均衡明确限于 Web 和桌面。[连接与可用性说明](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/docs/user/remote-access.md#L5-L65) · [按环境订阅数据流](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/packages/client-runtime/src/state/environmentStreams.ts)

**Orca**　电脑或远程服务器提供配对码、二维码或链接。可选 Relay、局域网、Tailscale。凭据归这台手机，改显示名或地址可以保留配对。设备列表移除条目与宿主撤权分别处理。手机回前台后可重新探测直连，失败时有限次重试并冷却。远端宿主是否支持某项功能还需运行时探测。[配对和撤权](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/docs/site/content/docs/mobile.mdx#L57-L83) · [线路恢复](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/transport/relay/mobile-relay-direct-upgrade-controller.ts) · [能力探测](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/transport/connection/runtime-capability-probe.ts)

**Kivio M1**　Kivio Link 登录发现已授权电脑，提供可信 HTTPS 独立配对入口。仅有普通 HTTP 的局域网二维码引导改用 Link 或安全端点。每台设备分别显示连接中、已连接、离线、授权失效、版本不兼容。只有新建工作且没有项目或 Bot 指定归属时才需要选执行设备。已有对象直接沿用所属设备。一台电脑不可用只影响自己的条目。重试、重新配对、移除本地连接、撤销对端授权应有不同反馈。

### 2.2 首屏和待处理

| 细节 | 竞品做法 | Kivio 决定 |
| --- | --- | --- |
| 首页结构 | Orca [五个入口](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/home/tabs/home-tabs.ts)分别是 Feed、Bots、Agents、Usage、Automations。[Feed](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/home/tabs/MobileHomeFeedTab.tsx)还放设备和 Tasks。[Bot](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/home/MobileHomeBots.tsx)及[活跃 Agent](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/home/MobileHomeActiveAgents.tsx)各取前三个。 | 首页 / Bots / 工作台 / 任务。设备、用量和个人设置收进设置。摘要可限量，待处理总数不能按预览条数计算。 |
| 找回对话 | T3 的[首页](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/features/home/HomeRouteScreen.tsx)支持搜索、项目和环境筛选。[Working 分区](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/docs/user/thread-sidebar.md#L42-L49)为 Beta，后台工作单列。完成、失败或等输入时重新浮到活跃区。 | 工作台提供最近、项目、集和搜索。首页按需响应程度排序。保留[项目与集的手排顺序](../../adr/0004-sidebar-group-order-is-manual.md)，不恢复全局切机或设备筛选。 |
| 区分等待对象 | [T3 的运行判定](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/packages/client-runtime/src/state/threadInbox.ts#L23-L38)优先排除待回答、审批、子代理请求。Orca 的 [Needs you](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/bots/items/phone-needs-you-asks.ts)从聊天树、子任务、授权请求和连接器汇总问题。[等待 CI 等外部结果](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/docs/site/content/docs/bots/index.mdx#L52-L59)另列。 | 同一问题只产生一个待处理项。登录失效、提问、确需确认的操作进入待处理。等待 CI 归进行中，普通完成归最近结果，无法继续且需人工介入的失败才置前。未读和待处理分别计数。 |
| 空与离线 | Orca 的 [Agents 列表](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/home/tabs/MobileHomeAgentsTab.tsx#L126-L205)区分首次清单未到、确实为空、失败和已完成。 | 没连过设备展示接入指引。暂时断线保留上次同步时间和只读内容。单台读取失败不得清空其他设备或显示“全部完成”。 |

## 3. Bot 与 Agent 如何分工

### 3.1 用 Bot 交代持续性工作

在本次核对的 T3 Code 移动端入口和手册中，未找到与 Orca 常驻 Bot 等价的身份、事项与记忆管理页。T3 子代理用于跟踪一次委派，Kivio 将其放在相关对话内。

Orca 的 [Bot](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/docs/site/content/docs/bots/index.mdx#L15-L58)固定在一台电脑，拥有工作目录、记忆、代理和自动化。编程工作可交给独立工作树里的执行会话，结果回到 Bot。手机的 [Bots 列表](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/home/tabs/MobileHomeBotsTab.tsx)跨已配对电脑和可达服务器聚合，支持搜索、分组、筛选。[Bot 面板](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/bots/MobileBotPanel.tsx)把事项、聊天树、文件和设置分开，可进入某次运行。查阅工作状态时不必翻聊天记录。

Kivio 首版提供两个同等重要的入口。

- **找人**　点 Bot 进入主对话或指定话题。可查看事项、历史话题和运行结果。对同名 Bot 显示设备差异。日常对话沿用 Bot 已选的代理，允许触发既有编排，不根据任务内容自动改用另一个代理。
- **找事**　首页点“日报需要补充范围”直接定位科技 AI 雷达的具体问题。查看问题时保持未解决，回答后再由所属电脑确认解决。其他客户端先回答时，旧页面更新为已处理。

M1 先做已有 Bot 的查看、对话、问题处理和结果回看。M2 增加对既有跨设备协作的跟踪、事项跟进与绑定任务控制。复杂的身份、记忆、技能、连接器编辑和模板导入留到 M3 评估。Orca 这些管理动作也存在[手机客户端与宿主版本要求](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/docs/site/content/docs/mobile.mdx#L85-L101)。

### 3.2 跨设备协作的边界

- Orca 的[跨机群组](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/docs/site/content/docs/bots/index.mdx#L72-L76)允许在群宿主的窗口发帖并提及远端 Bot。含远程成员时，手机可读，文档明确限制发帖，图片不会随帖子到达远端，停止群组也不保证停止远端工作。其[移动端房间路由](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/bots/MobileBotGroupChat.tsx#L76-L135)区分接入电脑和实际执行服务器。不能从存在群聊界面推断拥有全部写权限。
- T3 Code 允许通过[单向环境链接](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/docs/user/remote-access.md#L95-L108)委派。发起方可只读跟进远端会话，直接交互还需相应连接权限。[平台委派的子代理和供应商内部子代理](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/docs/user/subagents.md)有不同的交互方式。手机从父对话展开，是否能停止取决于[当前授权和工作类型](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/features/threads/useSubagentStop.ts)。
- Kivio 沿用[跨设备协作](../../design/kivio-platform/multi-device-workbench.md)。例如小 D 在 Mac 上接到任务，向 Windows 的编程助手询问执行结果，答复回到小 D 的原话题。首页只提醒一次最终结果，子任务另有必须回答的问题才单列。手机上可见结果不自动授予远程终端权限。只有宿主已接管交付才能显示“可离开”，仅有手机中转时明确提示需要保持在线。跨设备群聊和新建协作拓扑不阻塞首版。

### 3.3 从项目发起编程

T3 的[新建任务页](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/features/threads/NewTaskRouteScreen.tsx#L210-L328)把草稿和选中的环境、项目关联，还支持临时工作空间。Orca 支持从目录、分支或外部事项创建工作区，多台电脑可选时要求明确执行位置。启动后的会话出现在电脑上，桌面无需跟随手机跳转。[Orca 工作区创建](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/docs/site/content/docs/mobile.mdx#L25-L55) · [提交与初始化](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/new-workspace/creation/runtime/use-new-workspace-create-submit.ts)

**Kivio**　工作台打开已登记项目，列出该电脑可用的 Kivio Agent 与外部 CLI、模型和能力。首次发送固定项目、工作目录和设备。已有对话延续原配置。遵守[导入 CLI 的原目录约束](../../adr/0001-imported-cli-conversations-stay-on-their-cli.md)与[历史快照语义](../../adr/0002-imported-history-is-a-snapshot.md)。宿主缺少原 CLI 或目录时解释原因，禁止自动换机、换代理或在手机重建 CLI 历史。M1 优先已有项目，仓库克隆、复杂工作树管理留后。

## 4. 发送、断网、重启和中断

### 4.1 同一个发送按钮背后有三种动作

| 动作 | 发生在哪里 | 如何处理 |
| --- | --- | --- |
| 手机待发 | 手机还没交给宿主 | 可编辑、取消、移回草稿。不能显示已排队执行。 |
| 排下一轮 | 宿主已确认收到，当前轮仍在工作 | 显示宿主队列和回执。离开手机后宿主继续执行。 |
| 引导本轮 | 代理支持运行中接收补充指令 | 命中具体轮次。若这一轮已结束，保留原文，由用户决定是否发起新一轮。 |

T3 Code 在[输入框](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/docs/user/composer.md#L38-L56)区分队列与运行中引导，手机长按发送可选另一动作。离线草稿和附件可以恢复，且限定同一账号。[共享投递判断](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/packages/client-runtime/src/state/threadOutbox.ts#L24-L78)对待创建会话先等目录同步，再判断是否已存在。[手机投递层](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/state/threadOutboxDelivery.ts)用环境和对话定位目标，检查操作权限，对设置与消息分配关联命令编号，拒收后可还原草稿。

Orca 文档称聊天断线时顺序排队。[发送钩子](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/session/native-chat/composer/delivery/use-mobile-native-chat-offline-sends.ts#L53-L145)进一步区分刚连上、对话已就绪、原始终端正在等待回答。只有队首未暂停且上下文就绪才继续。[失败或应用重启恢复](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/session/native-chat/composer/delivery/mobile-native-chat-offline-sends.ts#L135-L176)后会暂停，用户可再编辑、恢复或删除。短暂掉线与隔天重开应分别验收。

### 4.2 Kivio 投递规则

1. **M1 存草稿。** 离线输入保存在原账号、原设备、原对话下。已发请求若回执丢失，显示“正在确认”，按原命令编号查宿主。无法判定时保留“结果未知”，不换编号自动再发。换账号、撤权后不得继续投递。
2. **M2 有限自动续发。** 仅既有对话中明确点过发送、确认从未出站的普通文本，在短断线后同一进程、授权和上下文仍有效时按序续发。重启、归档、目标改变、需要先回答问题或消息已过期时暂停。附件和语音先保留草稿。终端输入、审批、停止及运行任务命令不自动重放。
3. **M1 中断必须指向原轮次。** [当前远程停止入口](../../../src-tauri/src/remote_web/backend.rs#L1471-L1478)只传对话和作用范围。宿主须增加轮次比对后再开放手机停止。旧宿主禁用并说明需要更新。停止父任务时展示实际停止范围，不能推断其他电脑上的工作全部结束。
4. **回答按请求提交。** [T3 提问卡](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/features/threads/PendingUserInputCard.tsx)保存各题答案和附件，[审批卡](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/features/threads/PendingApprovalCard.tsx)按请求编号提交决定。Kivio 沿用原宿主策略，只呈现当前仍有效的请求。导航、查看、已读均没有批准的副作用。

## 5. 把电脑上的工作带到手机

| 功能 | 手机上的实现细节 | Kivio 取舍 |
| --- | --- | --- |
| 文件和 Diff | T3 [文件页](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/features/files/ThreadFilesRouteScreen.tsx)分流文本、图片、音视频、Markdown、表格和压缩包等预览。[批注选择](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/features/review/useReviewCommentSelectionController.ts#L36-L83)限定对话、区块和差异版本。Orca [文件管理](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/docs/site/content/docs/mobile.mdx#L51-L55)支持上传、改名、编辑和删除。 | M2 授权范围内只读文件、按轮次查看 Diff、展开上下文、复制片段回原对话。内容已变化时标记旧版本。大文件分段，二进制给出类型与大小。写文件及行级批注后置。 |
| 终端 | T3 [终端页](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/features/terminal/ThreadTerminalRouteScreen.tsx)区分读和操作权限，原生表面负责展示，专门处理粘贴和修饰键。Orca 的 [xterm 恢复游标](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/terminal/session/streaming/terminal-stream-resume.ts#L82-L112)按流标识和已渲染输出位置恢复。另有快捷键栏、逐字输入、复制和快捷取词。 | M2 只显示宿主允许的输出摘要，宿主不能提供受限只读视图时明确不可用。[现有远程终端按持有者分隔](../../../src-tauri/src/remote_web/backend/development.rs#L223-L229)，不接管电脑 PTY。M3 再评估交互、键盘、尺寸同步和断流重建。 |
| 预览网站 | T3 [隧道视图](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/features/browser/TunnelWebView.tsx#L59-L116)让手机 WebView 访问对应环境的回环服务，配合[有时效的访问票据](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/state/previewTunnel.ts)。Orca [浏览器](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/docs/site/content/docs/mobile.mdx#L151-L159)允许选择手机打开或由桌面浏览器打开并切换视口，电脑能收回控制。 | M3 优先评估当前项目开发服务预览。明确链接属于手机还是电脑，宿主离线后不悄悄跳到手机同端口。 |
| 快捷操作 | T3 [输入框](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/docs/user/composer.md)支持技能、引用和后续指令。Orca 的[快捷命令](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/docs/site/content/docs/mobile.mdx#L103-L112)与桌面同步，可按项目或全局保存终端命令、指定代理的提示词。 | M2 对宿主支持的文件引用和技能提供选择。M3 考虑收藏常用提示词。执行原始命令沿用终端权限，不能冒充普通聊天消息补发。 |
| Git 和代码托管 | Orca [源代码管理](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/docs/site/content/docs/mobile.mdx#L145-L149)可查看分支、暂存、提交、评论、处理冲突和 PR/MR。T3 [iOS 发行记录](https://apps.apple.com/gb/app/t3-code-remote-claude-more/id6787819824)包括 Issues、Linear、关联对话和 PR 筛选。 | M2 先看变更并继续交代 Agent。Git 写操作、PR、Issue、第三方任务集成均非首版门槛。 |
| 原生分享和附件 | T3 [分享收件箱](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/features/sharing/incoming-share-inbox.ts)把系统分享保存为可选目标的草稿。[上传](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/lib/attachmentUpload.ts#L307-L335)复用前核对环境和附件有效性，取消或失败时清理待上传记录。Orca [手机聊天](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/docs/site/content/docs/mobile.mdx#L85-L101)支持纯图片消息、多图、文件引用和斜杠指令。 | M2 相册、拍照、系统选文件、预览、取消和失败重试。换项目不复用另一台机器的附件编号。跨 App 分享接收可后置。 |
| 语音及朗读 | [T3 听写](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/docs/user/voice-input.md#L5-L17)在支持的 iOS 26+、Android 12+ 设备上默认本地转录，可选宿主或云服务。[朗读](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/docs/user/composer.md#L144-L154)可后台播放。Orca [切页处理](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/dictation/mobile-dictation-away-insert.ts)将转录写回原聊天草稿，终端方式只输入文字，不按回车。 | M2 语音转可编辑文字后由用户发送，切页继续保留原目标。标明识别位置，权限拒绝时可打字，不静默改投云端。后台朗读和实时通话后置。 |
| 外观和用量 | T3 [用量页及小组件](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/docs/user/usage.md)展示订阅额度。Orca [账号切换](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/docs/site/content/docs/mobile.mdx#L120-L124)能影响配对电脑上的账号，另有[手机独立主题、语言、终端缩放](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/docs/site/content/docs/mobile.mdx#L161-L173)。 | M1 手机主题和语言独立。用量后置到设置，首版不远程切换宿主供应商账号。 |

## 6. 定时任务、自动化与运行结果

**T3 Code**　[手机定时任务设置](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/features/settings/SettingsScheduledTasksRouteScreen.tsx)可选项目及代理，依据服务端时区展示时间，支持启停与立即运行。另有 [Labs 工作流](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/docs/user/workflows.md)，由服务器执行脚本并记录步骤检查点。手机[运行详情](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/features/workflows/WorkflowRunRouteScreen.tsx)支持时间线、答题与打开关联对话，问题再次提出会使用新一轮标识。[这次快照的导航定义](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/features/layout/workspace/navigation-tab-order.ts#L3-L5)特意把工作流留在常驻标签栏之外。发行记录和运行页证明有监看能力，无法据此推断每个版本都提供固定入口或完整流程编辑器。

**Orca**　首页的 [Tasks](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/home/MobileHomeTasksSection.tsx) 与 [Automations](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/home/tabs/MobileHomeAutomationsTab.tsx)分开。后者按一台电脑展示定时安排与最近运行，操作层把[创建、修改、删除、立即运行、查历史](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/automations/automation-operations.ts#L14-L86)拆成不同请求。Bot 也能在聊天中[安排定时或事件触发](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/docs/site/content/docs/bots/index.mdx#L78-L95)，执行依赖所属电脑在线。

**Kivio**　首版聚合多台设备的任务，沿用[现有领域定义](../../../CONTEXT.md#定时与自动化)。列表和详情区分下面三件事。

| 对象 | M1 只读 | M2 首版控制 |
| --- | --- | --- |
| 定时任务 | 绑定对话、宿主时区、下次执行、最近结果 | 暂停、恢复、立即运行。编辑简单时间安排按宿主能力开放。不会因为暂停计划中断已开始的回复。 |
| 自动化 | 触发条件、最新运行、当前步骤、失败原因 | 启停和运行已有流程，查看各步结果与移交话题。复杂画布留在电脑。 |
| 单次运行 | 触发、排队、执行、终态和输出去向 | 按具体运行编号执行可用操作。只在能证明结果已投递时展示送达，移交待确认单独显示。 |

Bot 事项仍归 Bot。若某事项关联任务，点击查看同一条运行记录，避免任务列表与 Bot 详情出现两个互相矛盾的运行状态。只接受 Host 提供的时间和状态，跨时区时并列显示手机与宿主两地的时间和时区。

## 7. 通知、回到前台与版本差异

| 层次 | T3 Code | Orca | Kivio |
| --- | --- | --- | --- |
| 系统入口 | [后台推送](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/docs/user/mobile-notifications.md)要求两端登录 Connect、宿主发布活动且手机获授权。只有独立直连时不提供这条后台推送链路。另有实时活动和 iOS 小组件。 | [按宿主注册](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/notifications/push-registration.ts#L111-L164)，先对账待撤销，再核对能力和用户授权。[桌面静音与手机推送](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/docs/site/content/docs/notifications.mdx#L32-L59)分开，推送可能含项目与代理文字。 | M1 宿主收件箱、站内待处理、模拟冷启动定位。M2 为满足凭据规范的通道接入脱敏推送，按 [01 第 5 节](01-architecture.md) 分平台验收。拒绝通知或服务不可用仍可打开 App 补读。M3 系统实时活动。 |
| 点击去向 | [深链接](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/features/agent-awareness/notificationPayload.ts#L37-L76)包含环境与对话，[响应处理](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/features/agent-awareness/notificationNavigation.ts)覆盖冷启动和重复响应。 | [路由](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/notifications/navigation/use-open-notification-route.ts)优先按宿主及会话目标打开，缺少会话时到对应宿主。 | 先恢复账号和目标设备授权，再核对通知、原轮次和请求。已处理显示最新状态，已撤权只提示失效。绝不按名字寻找替代。 |
| 兼容 | 连接、上传及隧道预览有不同失败状态。部分功能依赖更新宿主。 | [兼容协议](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/README.md#L232-L262)通过状态请求交换版本。固定快照[手机版本常量](https://github.com/stablyai/orca/blob/0736d9530b53cc3b031c2b3e0ca70dbc740ccccc/mobile/src/transport/connection/protocol-version.ts)为 3，桌面最低版本为 2。判断实际兼容性以握手结果为准，避免照搬 README 中“均可通过”的示例假设。新增能力另行探测。 | M0 逐项验证全功能宿主、旧宿主及只读授权。M1 对不可用操作说明原因，旧电脑不阻塞其他机器。 |

一个需要实测的差异是 T3 [文档](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/docs/user/mobile-notifications.md#L17-L20)将前台普通提醒描述为静音，而[前台处理函数](https://github.com/pingdotgg/t3code/blob/3f8d8df3c090d08352043872a3c922fb8be1584c/apps/mobile/src/features/agent-awareness/foregroundNotificationBehavior.ts)仅在目标与当前对话一致时明确抑制，其他场景还受上游发送及系统设置影响。Kivio 应直接规定同话题不重复弹、其他话题用站内提示、后台只提醒值得处理的结果，联调时分别检查。

## 8. 从研究结论到验收

采用 Mac A 和 Windows B 两台宿主，故意创建同名项目和同名 Bot。A 有可用 CLI，B 另有不同模型。手机测试覆盖 iOS 和 Android，执行人记录设备版本、宿主提交、账号范围、断线时机、原始命令编号及实际运行次数，测试材料中不记录凭据和用户正文。下表为待执行用例。

| 编号 | 场景与操作 | 通过条件 |
| --- | --- | --- |
| M0-01 | 连接当前版本的 A，分别让 B 运行上一支持版本、缺少写权限、报告不支持的新协议版本。 | 可按宿主单独判断发现、列举、读、写、取消、事件恢复能力，能说明每个被禁操作的原因。 |
| M1-01 | A 离线冷启动，打开 B 的项目，A 重连，再从 B 发消息。 | B 可独立加载。仅 B 收到。A 的草稿、桌面选中项目、手机主题都未变化。 |
| M1-02 | 电脑先答完 Bot 的问题，手机从旧通知进入，此时同一话题有新问题。 | 旧请求已解决，新请求仍在。已读不等于回答、执行或批准。 |
| M1-03 | 新建项目对话，受理后丢掉响应，手机杀进程再恢复。 | 已受理只执行一次，未知只按原编号核对。草稿不串到同名项目。 |
| M1-04 | 手机看到运行 R1，电脑结束 R1、开始 R2，再点旧停止按钮。 | R2 继续。旧宿主无法核对轮次时手机不提供可执行停止。 |
| M1-05 | 在 A 的 Bot 对话中触发既有编排，B 回复前退出手机，再回原话题查看。 | 已由宿主接管时原话题仅收到一份最终答复。若仅支持控制端中转，事前明确限制。 |
| M1-06 | 打开一条成功触发但结果尚未送达的日报。 | 能看出触发、运行、交付之间的差异并返回绑定对话。缺证据时不显示“已送达”。 |
| M2-01 | 短断线给既有对话连发两条文本，再分别复测重启、撤权、归档、跨账号。 | 仅上下文未变且确定未出站时按序续发。重启后暂停，撤权或换账号后隔离，归档可取回未发内容。 |
| M2-02 | 语音中切话题、图片上传时切网络，查看 Diff 后继续追问。 | 语音只回到原草稿，附件不会错传，返回后定位原消息，无权查看的文件和终端不泄露。 |
| M2-03 | 暂停计划、运行指定自动化，分别关闭通知权限和强退 App，再恢复。 | 已受理工作独立执行。无系统推送时也能补读。冷启动点击同一通知只导航一次。 |
| M3-01 | 评估终端交互、开发预览、群组与锁屏活动。 | 每项先证明目标绑定、独立授权和退出恢复。未达标可分别延期，不阻塞首版。 |

**开发顺序**　先证明一条跨设备对话能正确受理、跟踪、回答和结束，再扩展编程视图、任务控制及输入方式。M1 交付可独立安装的 Android 体验 APK，M2 完成 Android 首版并交付升级 APK。iOS 随后复用相同业务用例，单独验证平台能力与安装流程。各平台首版以 M2 及[架构验收项](01-architecture.md)为准。各页面空态、错误态、交互与可访问性由[设计 PRD](03-mobile-design.md)统一定义。
