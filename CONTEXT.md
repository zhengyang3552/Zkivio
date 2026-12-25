# Kivio

Kivio 是一个桌面与无头双宿主 AI Agent 工作台：统一承载内置 Agent 循环、本机外部编码 CLI 编排、数字员工 Bot 与消息渠道、定时与自动化任务，并附带可选的屏幕辅助工具（翻译、OCR、Lens 视觉问答）。

## Language

### 运行时与会话

**外部 CLI 代理**：
用户本机已安装、被 Kivio 驱动来充当某条对话后端的编码 CLI（claude、codex、grok、kimi、gemini、opencode、hermes、pi、dsh、antigravity）。
_Avoid_: 第三方 agent、外部模型

**内置运行时**：
Kivio 自己的 agent 循环。与外部 CLI 代理是同一条对话上二选一的关系。
_Avoid_: 本地 agent、原生循环

**按需工具**：
内置运行时中不进入模型工具列表的低频原生工具（自动化、定时任务、配置、页面回复、记忆等）。系统提示只列一行目录，模型用 `read tool://` 查看、`write tool://<name>` 或直接按名执行，授权按被调用工具判断。与之相对的是**常驻工具**。划分见 ADR-0008，设置可关闭。
_Avoid_: 延迟工具、隐藏工具、插件工具

**原生会话**：
外部 CLI 自己维护的那份对话历史，存在该 CLI 自己的目录或数据库里，由该 CLI 自己的会话 id 标识。Kivio 不持有它的真身。
_Avoid_: CLI 会话、上游会话

**会话绑定**：
一条 Kivio 对话与一条原生会话之间的对应关系。绑定存在时，这条对话的续聊由对应的 CLI 用原生会话 id 承担。
_Avoid_: 会话映射、session 关联

**工作目录**：
一条原生会话被创建时所在的目录。它同时决定两件事：这条会话属于哪个项目，以及某些 CLI 能不能续上它。
_Avoid_: cwd、工作区、workspace

### 技能加载

**内置技能**：随应用安装包附带的普通技能，不需要用户另行安装。与用户技能共用发现、解析、启停和调用流程；同 ID 按项目、插件、个人/共享、额外目录、应用附带目录的扫描顺序取第一份。业务代码不按具体技能名选择或强制加载技能。

**对话技能目录**：内置运行时在对话初始化时发现技能的名称、描述和路径，后续发送、重试、压缩及窗口切换复用这份内存快照。`/reload` 重新发现当前对话的技能；失败保留原快照。应用重启后首次使用旧对话时重新初始化。技能正文在使用时从已知的 `SKILL.md` 路径读取，不遍历或注入技能的全部资源文件。外部 CLI 原生技能仍由 CLI 管理；Kivio 附加的技能复用对话目录，资源副本按会话隔离，正文变化或 `/reload` 后重新暂存，复制失败保留旧副本并报告错误。插件提供的技能、角色和 Hook 在同一份对话资源快照中加载，主对话和子代理复用；`/reload` 一起刷新，失败保留旧快照。插件启停会使快照失效，下一次使用重新加载。

### 子代理协作

**子代理**：
由主代理通过 `task` 委派工作、拥有独立对话历史的协作对象，按 OMP 设计实现（见 ADR-0007）。完成一轮后进入空闲，仍可通过消息继续工作。
_Avoid_: 一次工具调用、临时函数

**子代理状态**：
running（运行中）、idle（空闲）、parked（会话已释放、记录保留）、aborted（已 kill）。与单次运行状态、后台作业状态分开表达。
_Avoid_: 用一个状态同时表示运行结果和代理存活

**代理消息（IRC）**：
代理之间经 `write agent://<id>` 发送的消息。发送不等待回复；运行中的收件方在步骤边界接收，空闲的被唤醒开一轮，parked 的先复活。
_Avoid_: 补充消息、留言、继续子代理

**Kill 子代理**：
中止其当前回合并标记 aborted，保留记录；再次发消息会复活为新一代。
_Avoid_: 删除子代理、撤销任务

### 上下文

**清空上下文**：
用户手动切断当前对话发给模型的历史窗口。切断点之前的消息仍显示在时间线上，但不再进入后续请求，也不再进入压缩。仅内置运行时（Kivio Agent / Kivio Chat）。
_Avoid_: 清除对话、删除上下文、reset context、new chat

**换模型回答**：
对最后一轮同一条用户问题再请另一个模型作答。已有回答保留，新回答进入多答组；续聊默认用新回答。仅内置运行时（Kivio Agent / Kivio Chat），规划模式不可用。
_Avoid_: 切换模型、重新生成、@模型

**旁路提问（Side Ask）**：
在右侧边栏打开的临时追问面板（macOS `⌘E` / Windows `Ctrl+E`，或划词浮动胶囊触发），可附带当前对话的只读上下文与划词引用，独立流式作答而不污染主对话的持久化消息历史，支持一键将结论摘要带回主输入框。旁路会话仅驻留内存（不落盘、不纳入备份），后端活动流由 `SideAskState` 统一管理取消句柄。Bot 页面右侧边栏默认不展示旁路提问标签，但仍支持按需唤起并返回。
_Avoid_: 子对话、分叉对话、主对话追问

### 远程网页访问

**远程网页控制面（Remote Web）**：
由宿主机内置 `remote_web::RemoteWebGateway` 可选开启的本机 HTTP/WebSocket 网关（默认回环 `127.0.0.1:3773`，支持局域网 / Tailscale / SSH 隧道 / Kivio Link 访问与移动端 PWA 界面）。HTTPS 和浏览器认可的本机安全上下文使用设备 ES256 密钥和 DPoP 进行直连授权；局域网 HTTP 网页只向同源宿主提交 5 分钟一次性配对码，通过 `HttpOnly; SameSite=Strict` 会话 Cookie 维持登录。宿主的 Remote Web 认证文件保存在应用数据目录 `remote_web/auth.json`（`0700`/`0600` 原子写入，不入库、不纳入备份、严禁系统钥匙串）。远端复用桌面 React 前端与 Tauri 协议桥，所有命令由单一策略清单按四档信任边界统一裁决（见 [ADR-0009](docs/adr/0009-remote-command-policy-and-tiered-trust.md)）：`LocalPhysicalOnly`（屏幕级工具、全局热键、`launch_at_startup`、macOS iMessage 与本机弹窗/文件打开等）永不远程暴露；`LocalAdminOnly` 仅限宿主机本机管理端或 CLI（配对管理、会话吊销、主令牌重置、Kivio Link 宿主审批、备份导入导出与 Vault 等）；`SessionBasic`（局域网 Cookie 基础会话与受限会话）可读写日常对话、Bot 与常规偏好，并保持严格参数守卫（禁止修改项目根目录、改动 hooks/MCP/LSP/工作目录/审批策略设置、编写或测试宿主命令/文件/剪贴板自动化节点、修改定时任务 Shell 预检及改动自托管 IM `serverUrl`）；持有绑定设备公钥指纹与 `environment:full` 作用域的 `OwnerFullDevice`（ES256 DPoP / Kivio Link 全权设备会话）开放与主力设备对等的项目根目录、开发/Git/终端、MCP/Hooks/LSP/工作目录/审批策略设置、宿主自动化节点、定时任务 Shell 预检及自托管 IM（OneBot/Mattermost/Matrix）`serverUrl` 配置。所有远端档位均严守跨档红线：静态资产仅按白名单开放媒体/附件子目录（`private_asset` 显式排除 `external-cli-providers/` 与凭据/配置/SQLite），项目根目录与工作目录严禁指向或包裹 `app_data_dir()`，`launch_at_startup`、`hotkey_bindings` 与 `imessage` 始终禁止远端修改，`access:read` / `access:write` 受限作用域天花板不变。远端 RPC 拒绝统一返回结构化 403 错误码（`local_only`、`local_admin_only`、`requires_full_device`、`policy_denied`），WebSocket `hello` 帧携带 `sessionTier`，前端据此区分本机物理能力（`hostPhysicalTools`）与会话权限档位。独立宿主 `kivio up` 可直接处理远程 RPC，无需启动桌面窗口。

**Kivio Mobile**：
独立的手机控制端，通过同账号 Kivio Link 或可信 HTTPS 直连已授权宿主。项目、Bot、对话和任务归属执行环境，连接线路和授权主体各自独立。写操作在原环境和原授权主体下按命令编号核对。原生提醒可在双方支持时单独续租，提醒授权不授予远程操作权。详见[手机端接入约定](docs/prd/mobile/04-integration-handoff.md)。

**多设备工作台**
用户通过[多设备工作台](docs/design/kivio-platform/multi-device-workbench.md)查看已授权设备的项目、Bot、最近对话、待处理事项和定时任务。每个实体的地址包含所属环境、类型和本地 ID。切换视图或更换连接线路不改变执行归属。已建立完全访问的持久宿主连接后，符合权限的 Bot 可通过 `bot_send` 自行发现、询问和委派对端 Bot，答复自动唤醒发起话题。工作台保留手动转交，默认自动回传，也可按次选择先确认。
_Avoid_: 云端 Web 版、远程 SSH 终端

### 侧栏分组

**Bot（数字员工）**：
侧栏一级「Bots」分区中拥有独立家目录（`<appDataDir>/bots/<slug>/`，含默认 `memory/`、`skills/`、`references/` 与 `inbox/` 目录）、长期灵魂（`SOUL.md`）、受守卫长期记忆（`MEMORY.md` + `memory/`）、家目录专属技能（`skills/<id>/SKILL.md`，仅该 Bot 独享并按需读取，文件变更时自动热刷新会话技能目录与托管 `AGENTS.md`）、可选关联知识库（`knowledgeBaseIds`）与交付事项看板（`Items`）的持久协作实体。文件归属遵循「家目录 · 项目 · 通用临时工作空间」三方边界：支撑该 Bot 跨任务长期复用的专属参考资料、持续积累库、自用脚本与模板自包含在家目录（如 `references/`）内，严禁在 `SOUL.md`、`MEMORY.md` 或定时任务中依赖通用聊天工作空间路径；具体业务项目的代码与文档留在原项目目录；一次性外部草稿与临时测试产物不囤入家目录。一条对话的 `bot_id` 与 `project_id`、`set_id` 三者严格互斥；Bot 的主对话（Home Chat，常驻禁止直接删除或归档）与子话题对话只归属该 Bot，不进入普通「最近」列表。底层大脑可跟随聊天默认、固定为内置运行时，或绑定本机外部 CLI 代理，切换大脑时家目录文件、专属技能、关联知识库与事项看板保持不变。挂载知识库后，主对话、子话题、子代理与画布自动化无头执行自动开放知识库检索工具（内置运行时 `knowledge_search` / 外部 CLI 经 `Kivio-server` 调用 `kivio_knowledge_search`），并在常驻提示词中向 Bot 告知已挂载知识库的名称、ID 与文档计数。普通 Agent 对话、接入 `Kivio-server` 的本地 CLI 与已有顶层 Bot 均可通过按需工具 `bot_send` 查看内置模板（`templates`）并直接新建 Bot（`create`，可选附带 `knowledge_base_ids` 挂载知识库）；子代理、受委派子对话、定时轮次与只读模式禁止创建。附带初始任务创建时自动跳过首轮破冰问候、写入 `SOUL.md` 并将任务投递给新 Bot 立即执行；未附带任务时保留首轮破冰问候。Bot 既可直接在家目录完成日常检索、脚本计算、文件读写与页面回复，也可对已登记项目代码或耗时任务委派子代理并关联事项跟进（事项支持关联 `delegation`、`schedule`、`automation`、`url`、`file`；关联定时任务或画布自动化完结时自动唤醒 `waiting` 事项），还可在自动化画布的 `action.agent` 节点中作为运行身份无头执行步骤。每个 Bot 独立持有记忆，默认仅只读继承全局 L1 个人偏好，不反向改写全局记忆，并可挂载多个外部消息渠道连接器（通过全局消息渠道池统一管理状态与凭据，支持 1 Bot ↔ N 渠道）。
同一用户的两个 Bot 共享一份私聊记录。每次提问或移交开启一次往来，回复引用具体原话，并沿该次往来返回原话题。双方继续用各自的执行会话和工具权限。
_Avoid_: 把 Bot 等同于无状态「助手」或无目录对话「集」

**Bot 群聊（数字员工群组房间）**：
侧栏「Bots」分区中与单个 Bot 并列的一级多数字员工协作房间（路由 `#chat/groups/{groupId}` 及子话题 `#chat/groups/{groupId}/{threadId}`），配置与房间时间线统一存放在 `bots.sqlite`（`bot_group_rooms`、`bot_group_room_messages`、`bot_group_room_turns`）。群聊采用「共享房间时间线 + 每成员独立席位会话」架构：每个在席成员在主房间及每个群子话题中各持有一条独立的席位 `Conversation`（ID 前缀 `conv_bgs_`，`bot_id` 绑定该成员，工作目录为其家目录，不在单 Bot 普通子话题列表中重复展示），天然支持内置运行时与不同本地外部 CLI 代理混编，并各自保留 `SOUL.md`、`MEMORY.md`、专属技能、挂载知识库与权限档位。每次唤醒成员席位时，按 UTF-8 字节预算动态拼入自该成员上次发言以来的增量房间对话（`<quoted_room_history>`，声明为带署名背景数据而非指令）。房间支持三种默认回复模式（指定默认主理 Bot、全体成员 `all`、仅提及 `mentions`）、空白化掩码 `@Name` / `@everyone` 词法路由（过滤代码块、引号、文件路径与引用历史，兼容中日韩无空格粘连）、双轨群内协作（回复正文 `@Name` 公开接力 + 席位内 `bot_send` 结构化同群提问/移交，互斥防重唤醒）、单次人类发言下连续自动接力 6 跳熔断卡片（可一键点击继续）、单成员或全房间序列水位急停（`stopped_through_sequence`）以及底部内联多成员工具审批与追问停靠栏。详见 [Bot 群聊设计方案](docs/prd/bot-group-chat.md)。
_Avoid_: 让多个不同运行时或家目录的 Bot 共写同一条底层 `Conversation`；把群内 `bot_send` 逃逸投递到群外话题

**消息渠道（IM）**：
面向 Bot 的全局即时通讯接入网关，领域负责人为 `src-tauri/src/im/`，全部 13 大平台均采用免公网 IP 纯出站或本机直连：飞书/Lark（Protobuf WSS、流式卡片、`Typing` 表情、引用拉取与一键扫码建应用）、企业微信（智能机器人 WSS 原生流式与主动回退）、个人微信（腾讯 iLink 扫码登录、长轮询、`ref_msg` 引用与 CDN AES-128-ECB 双向媒体）、QQ（官方 Bot API v2 WSS、一键扫码 AES-256-GCM 解密、原生 Markdown 自动降级缓存、私聊原生流式与出站媒体）、Telegram（长轮询、代理、`sendMessageDraft` 流式草稿、内联引用与 `✍️` 表情）、钉钉（Stream Mode WSS、`sessionWebhook`/OpenAPI 回复与媒体收发）、Discord（Gateway v10 WSS、引用、附件、`typing` 与 `🤔` 表情）、Slack（Socket Mode WSS、`chat.update` 流式编辑、Thread 与 Block Kit 审批按钮）、QQ 个人号（OneBot v11 正向 WS、CQ/消息段解析、`get_msg` 引用与传图）、KOOK（Gateway v3 WSS、KMarkdown、引用与媒体）、Mattermost（WS v4、`root_id` 话题与文件）、Matrix（Client-Server v3 `/sync`、`m.mentions` 与 MXC 媒体）以及 macOS iMessage（只读 `chat.db` 轮询、`attributedBody` 解码与安全 `osascript` 发送）。

每条渠道归属一个 Bot，一个 Bot 可以挂载多个渠道。智能会话路由（`smart`）默认将私聊汇入 Bot 主对话，并为每个群聊建立独立子话题。渠道支持 IM 聊天口吻优化、实时边生成边分段气泡（含句末句号轻清洗）、连发消息防抖合并（默认 1.5 秒，斜杠指令即时生效）、复用本地无头浏览器的浅色卡片文转图（T2I，弱渲染/长文自动转图并可无感回退纯文本）、入站语音自动转文字（STT）、耗时工具进度提示、引用消息解析、群聊背景记忆滑动窗口（Group ICL）、30 秒空 `@` 等待续接、唤醒前缀、忽略 `@全体成员`、每会话滑动窗口限流与发件人黑名单。

渠道配置统一存放在 `im.sqlite`。凭据密钥仅保存于本机应用私有目录（`im/credentials/*.json`，Unix 下目录 `0700`、文件 `0600`，不写库且不触发系统钥匙串弹窗），唯一身份指纹防止同一凭证重复连接。「设置 → 消息渠道」（`#chat/settings?tab=im`）与 Bot 设置内联区共用后端状态。渠道提供实时状态灯、陌生人 6 位配对码审批、安全围栏、`NO_REPLY` 静默抑制、入站附件落盘、IM 侧工具审批（按钮或 `/approve`、`/always`、`/deny`）以及定时任务与 NeedsYou 事项主动推送。
_Avoid_: 使用系统钥匙串（macOS Keychain / Windows 凭据管理器 / Rust `keyring`）保存凭据；在每个 Bot 记录中分散保存多份互不感知的 IM 凭据或将 Secret 写入业务 SQLite / 明文共享配置

**集**：
助手之上的人设分组，不带根目录；持有自己的系统提示词和默认助手。一条对话要么属于一个集，要么属于一个项目（或一个 Bot），三者互斥。
_Avoid_: 分组、文件夹、collection

**项目**：
带根目录的对话分组。该目录决定这个项目下的对话默认在哪读写文件。
新对话起始页可选择或添加项目。选中带 Git 仓库的项目后，可在输入栏创建并检出分支，或选择在首次发送时为对话创建独立工作树。标题栏工作区面板也提供 Git 分支、提交推送和差异统计，仅关联项目的对话显示；无项目聊天（包括集内聊天）不显示，即使已有工作目录。
_Avoid_: 文件夹、workspace

**附加目录**：
一条对话在项目主目录之外额外授权给 agent 的文件夹。不改变这条对话属于哪个项目，也不改变导入/续聊用的工作目录。相对路径仍落在主目录；读写附加目录须用绝对路径。
_Avoid_: workspace、多根工作区、cwd、第二个项目

**手动顺序**：
集和项目在侧栏里自上而下的排列，只由用户拖拽决定，不随时间或使用频率变化。

**钉住**：
把集/项目里的某条对话固定在某一行。该分组内其余对话仍按最近更新倒序填在剩下的位置。「最近」列表里的对话不可钉。
_Avoid_: 置顶、锁定、手动排序对话

### 定时与自动化

**定时任务**：
按计划（一次 / 每天 / 每周 / 每月 / 每隔 N 分钟 / 每年 / Cron）、本地文件变更监听（`FileWatch`）或本机 Webhook 回调把一段提示词当作用户消息发进**一条绑定的对话**。保存时选一条已有对话，或当场新建一条（标题为任务名）并绑定；之后每次运行都发到这条对话（原绑定对话被删除后，允许在编辑器中重新绑定或新建替代对话）。对话里由模型创建的定时任务绑定当前对话。目标对话正在回复时排队，等它结束再发；支持按单次运行取消排队/预检或中断正在进行的回复；编辑、暂停或删除任务会撤销尚未开始发送的排队运行，已开始发送的回复继续完成。支持按任务配置漏跑宽限期（默认 30 分钟，旧任务缺省 5 分钟）与对定时/文件变更触发执行的 Shell 前置预检命令（退出码 0 才唤醒 AI，非 0/超时跳过）；文件变更监听采用操作系统原生通知（自动忽略 `.git`、`node_modules`、临时文件及 Bot 家目录内部记忆文件，支持通配符过滤与防抖静默合并窗口，并以随机隔离标签注入 `{{files}}` / `{{watch_path}}` 变更路径）；Webhook 回调地址基于 `Kivio-server` 回环服务按需生成、轮换与吊销，支持配置唤醒前事件过滤器（匹配 `body` JSON 路径、`headers.*` 或 `query.*`，未命中请求零 Token 静默跳过且不消耗 60 秒限流冷却），提示词显式使用 `{{body}}`/`{{body.path}}`/`{{headers.*}}`/`{{query.*}}`/`{{request}}` 时以随机隔离标签安全注入请求数据；连续相同的超时、预检或前置过滤跳过记录自动折叠为单条计数。每次运行的绑定与提示词来自同一份任务定义，运行完成后记录回复摘要（8 KB 上限）与当轮 Token/费用汇总；旧运行结果不能停用修改后的任务，删除后的迟到结果不能重建运行记录。只有实际定时轮次限制递归创建/修改任务，排队不限制当前用户轮次。绑定的对话被删除后任务停用。Bot 主对话由系统重建时，原来绑定到主页的任务会迁移到新主页，并保留原有的启用状态和调度。日历计划遇到夏令时不存在的时刻跳过当次，仍继续寻找下一有效日期。与自动化是两套独立的东西。
新建任务对话可以沿用默认代理，也可以选择 Kivio Agent、Kivio Chat 或已启用且可用的 CLI。选定项目后，编辑器从该项目探测 CLI 的模型。运行时、模型和权限保存在对话中。任务绑定已有对话时沿用它当前的配置。CLI 报错或回复被中断时，任务历史分别记为失败或中断。
在接入 Kivio-server 的本地 CLI 对话中，用户可以直接要求安排未来的工作。仅要求安排时，模型用 `schedule` 将提示词保存到当前对话，到点再执行。每日任务省略时刻时采用本地 09:00。成功回执可直接进入对应定时任务详情页并提供快捷运行，任务卡片与详情页均可返回绑定对话。
_Avoid_: 自动化、cron job、定时触发器、每次新建对话

**自动化**：
画布上由触发器、动作和逻辑节点连成的工作流（类似 n8n）。它自己的定时触发器只启动工作流，不向用户对话发消息。提供独立的 `action.bot`（数字员工）主流程节点，支持多 Bot 直观串联接力：可选「在流程内处理并继续」（沿用该 Bot 的大脑、家目录、`SOUL.md`、受守卫 `MEMORY.md` 与事项工具无头执行并将结论传给下一步）或「移交到 Bot 对话跟进」（正式投递到该 Bot 的主对话或新建独立子话题）；通用 `action.agent` 节点支持内置运行时、外部 CLI 代理与精细工具/技能插槽。内置运行时与接入 `Kivio-server` 的本地 CLI 均可按需调用 `automation` 工具管理与运行工作流。未启用的草稿允许配置不完整；启用与整条运行使用同一份后端校验。列表支持按名称/状态筛选、展示触发详情与参与 Bot 标识、最近运行结果并在列表行直接触发立即运行。编辑器支持撤销重做、热键录制与冲突提示、显示保存状态，保存失败可重试，点击返回时保留未保存草稿；运行记录可打开查看当次逐节点输入、输出、错误并定位画布，历史详情不改变当前运行状态。节点检查点只更新当前运行文件；新运行首次落盘时清理超出保留数量的旧历史。
_Avoid_: 定时任务、workflow hook

**任务页**：
侧栏「任务」将定时任务与自动化列表收拢为两个标签，记住上次使用的标签，首次默认定时任务。路由支持 `#chat/schedules`（列表）、`#chat/schedules/runs`（全局运行看板）、`#chat/schedules/{id}`（单任务详情与单次运行详情）、`#chat/automations` 与 `#chat/automations/{id}`；自动化画布保持独立全屏编辑。定时任务列表提供搜索、多维筛选（状态/上次结果/项目/代理）、排序、键盘上下选择回车进入详情与右键菜单；单任务详情展示健康概览条（最近状态、下次执行、累计用量）、预检/Webhook 管理与最近运行记录；双栏编辑器支持顶栏模板套用。定时任务列表和侧栏共用一份包含任务定义与活动运行的后端订阅快照，重开窗口恢复「排队中 / 运行中」，迟到快照不覆盖更新的事件。绑定启用且未完成任务的对话在侧栏显示小时钟，提示任务名称。运行事件更新列表状态和打开的运行记录；编辑器保留既有目标、Cron 表达式与间隔锚点。
页面顶部的「定时任务 / 自动化」胶囊切换与「任务」标题同行，复用插件市场的分类切换样式；保留数量、键盘切换及各标签的操作按钮。

### Kivio-server

**Kivio-server**：
Kivio 向外部 CLI 代理提供工具的统一本机 MCP 服务。一个应用实例共用一个服务端口，按对话凭据分配工具权限。内置运行时直接调用同一份工具实现。生命周期、权限边界及验收要求统一见[工程规范](docs/engineering-standards.md#kivio-server-统一提供本机-mcp-工具)。实现由应用持有的 `app_mcp::KivioServer` 统一负责。
服务通过 `serverInfo.icons` 声明应用标志的透明 PNG。Kivio 作为 MCP 客户端时，在 MCP 列表自动显示服务声明的图标，按明暗主题选择，缺失或加载失败回退默认 MCP 图标。传输与图标校验规则仍以工程规范为准。
_Avoid_: 为不同本机入口重复注册独立的 Kivio MCP 服务

**编排子对话**：通过 Kivio-server 或内置运行时创建的独立聊天对话，可在侧栏打开。本地 CLI 与 Kivio Agent 均可调用 `orchestrator_capabilities` 或 `kivio_thread_list`（传入 `{"view":"agents"}`）查看可选代理（含已启用配置提供商的 `kivio` 及已安装的本地 CLI），再向 `delegate_task` 传入 `agent` 和 `task`。省略 `agent` 时沿用当前运行时。子对话默认继承工作区（显式指定已登记项目或工作树时保存独立工作区授权），按目标代理的权限模式运行；本机 Kivio-server 委派与相关工具调用在任意权限档位下均自动放行，不弹出确认卡。子对话可在配置的委派深度内继续派工，默认允许两层。各对话可在同一 Bot 隔离边界内通过 `kivio_thread_list`、`kivio_thread_search`、`kivio_thread_read`、`kivio_thread_wait` 与 `kivio_pending_request(list|read)` 全向发现与读取父子、兄弟及同工作区对话（暴露 `current_thread_id`、`parent_thread_id`、`relationship_to_parent`、`waiting_for_input` 与 `pending_question_ids`），并在不越过调用方运行时权限与工作区天花板的前提下，通过 `kivio_thread_send`、`kivio_thread_interrupt`、`kivio_pending_request(respond)` 等对可达目标对话执行全向消息投递、运行中引导（steer）与提问代答；非直属父发子消息自动附带发送方线程归属标头与 `sender_thread_id`。异步子对话在运行中发起公开用户提问时响应式唤醒父对话（活跃轮次内确认投递 steer，否则进入优先唤醒队列，提问已解或任务结束时自动消解过期唤醒），并在完成时按父对话合并多任务完成唤醒、内联最多 16 KB 的校验结构化输出与最终回复正文（超出上限或已截断时回退 `task_status` 读取）；父对话对已结项委派子对话继续发送新轮次会自动延续为新一轮委派并再次唤醒。

**编排消息队列**：聊天 CLI 与内置运行时提交的待发送文本，按目标对话持久化。待发项支持读取、编辑、取消、重排与提升为运行中引导（`promote_to_steer`），提问阻塞中的轮次拒绝盲目 steer 并引导先处理 `kivio_pending_request`。子代理提问唤醒享有优先出队通道。聊天发送入口取得空闲预留后领取下一项，已领取的项保留同一消息 ID。用户在编辑器里的窗口内队列由编辑器管理。

### 页面回复

**页面回复**：
代理用 `html_render` 发布一个自包含 HTML 页面（图表、表格、示意图、界面草图；支持内联 `html` 或会话目录内绝对 `.html` 文件 `path`，免去微调时整页重传），页面无边框地显示在对话时间线里、回复正文上方，默认附带可覆盖的 `8px` 外留白并自动适配高度（`height` 可选，缺省 420px 占位后由 `ResizeObserver` 自适应至 20000px 上限），跟随应用主题（T3 同名变量 `--background`、`--foreground`、`--card`、`--border`、`--chart-1..6`、`--radius` 等），悬停提供全屏与在浏览器打开。页面脚本可在用户点击事件中调用 `window.sendPrompt(text)`（或 `window.kivio.sendPrompt(text)`）将后续意图回传给当前对话；流式输出的 ` ```html ` 代码块支持按需开启单 iframe 增量 DOM diff 实时预览。`html_preview` 供复杂图表/SVG/交互视图按需自查，同样支持 `html` 或 `.html` 文件 `path`，在无头浏览器里按回复栏宽度（默认 728px、截图高度上限 4000px）与当前应用外观的非透明画布底色截图，返回截图、内容高度以及控制台与资源加载报错（CDP `Log.entryAdded`），并支持通过可选 `guidelines` 参数按需返回分类设计规范（省略 `html`/`path` 时不启动浏览器）；同一对话连续未发布预览设有预算上限（2 次无错预览或 4 次总预览后跳过截屏直接提示发布，发布或闲置后重置），避免代理陷入无休止的像素微调循环。页面存为会话附件 `htmlrender-<uuid>.html`，随会话删除、分叉复制、未被引用时由附件回收清理；以沙箱、无同源、独立预览源加载。拒收 CSS 中的视口高度单位；本地 HTML 文件须位于会话允许目录且文件头为 `<!doctype html>`/`<html>`；本地图片只从会话工作目录与附件目录内联并校验文件头，单图 10 MiB、整页 25 MiB。截图优先使用系统 Edge/Chrome，没有时从官方 Chrome for Testing 下载一次到应用数据目录 `html-preview-browser/`；浏览器不可用不影响发布。内置运行时进程内直接调用。Claude、Codex、Pi、dsh 与本机 ACP 代理经 `Kivio-server` 调用，接入方式见[工程规范](docs/engineering-standards.md#kivio-server-统一提供本机-mcp-工具)。本机 Antigravity 通过 `tool_search` 和 `tool_call` 使用两个 HTML 工具。WSL 启动的代理仍可用 ```html 代码块预览。
对于第三方 MCP Server 声明的 **MCP Apps（SEP-1865）** 交互界面：Kivio MCP 客户端在握手能力中声明 `io.modelcontextprotocol/ui`，保留工具 `_meta.ui.resourceUri` 与 `_meta.ui.visibility`（仅含 `app` 的工具对模型隐藏但允许同服务 UI 调用）。带 `ui://` 资源的工具完成调用后，宿主拉取 HTML 资源并按资源 `_meta.ui.csp` 收紧 CSP 在独立沙箱源中内联渲染，通过 JSON-RPC over `postMessage` 完成 `ui/initialize`、`tool-input` / `tool-result` 推送、主题同步、尺寸自适应、`ui/message` 回传对话及严格同服务的 `tools/call` 代理。
_Avoid_: 网页卡片、artifact

### 导入

**导入**：
把一条已存在的原生会话变成一条 Kivio 对话：历史被解析出来用于显示，同时建立会话绑定。导入不复制历史的所有权——真身仍在 CLI 那边。
_Avoid_: 迁移、同步、导入历史

**续聊**：
在一条已导入的对话上继续对话。始终由原来那个 CLI 承担，不能改由内置运行时或另一个 CLI 接手。
_Avoid_: 恢复、resume、接管

### 应用更新

**右下角更新浮卡**：
开启「自动检查更新」（`autoCheckUpdate`）后，主窗口每次首次打开或从后台重新呼出（`chat-open-request`）时静默检查 GitHub Releases，发现新版本即在主窗口右下角展示亮色更新卡片，与左下侧栏更新图标及「设置 → 关于」共用 `appUpdateStore.ts` 的同一份检查结果与下载进度。点击「更新」原地切换为下载进度条，支持收起到侧栏图标并随时重新展开。

**重大更新专属导览弹窗**：
仅针对重磅功能或大版本更新手工编写的双栏导览模态框（`src/chat/releaseHighlights/`），不是每个版本都有。发版前须先向用户确认本次版本是否制作该弹窗；确认制作时在 `catalog.ts` 的 `RELEASE_HIGHLIGHTS` 中登记唯一 `id` 与目标版本规则，老用户升级后首次打开主窗口展示一次，关闭或执行主操作后写入 `seenReleaseHighlights` 不再重复弹出；全新安装完成新手引导时自动记为已读。
