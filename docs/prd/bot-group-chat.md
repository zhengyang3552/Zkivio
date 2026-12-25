# Bot 群聊（数字员工群组房间）设计方案

本方案定义 Kivio 工作台内的多数字员工群聊（Bot Group Room）：将本机多个不同职责、不同底层运行时（内置 Kivio Agent 与任意本地外部 CLI 代理）的 Bot 编入同一协作房间，共享房间时间线、支持群内多子话题（Threads）、`@Name` / `@everyone` 点名路由、默认回复策略、双轨 Bot 间协作接力与自动接力熔断，并完整支持桌面端与 Remote Web 远程访问。

既有 `bot_groups` / `bot_group_post`（单源 Bot 向多 Bot 扇出私聊的移动端兼容接口）保留原契约不变；新群组房间使用独立的 `bot_group_room_*` 持久表与命令集。

---

## 1. 核心架构：共享房间时间线 + 独立成员席位会话

群聊不把多个 Bot 混写进同一条底层 `Conversation`：不同外部 CLI（Claude Code、Codex、Gemini、Antigravity 等）各自持有原生会话，且各 Bot 拥有独立的家目录、`SOUL.md`、`MEMORY.md`、专属 `skills/`、挂载知识库与权限档位。

因此采用 **「共享房间时间线（Room Timeline） + 每成员独立席位会话（Member Seat Conversation）」**：

| 对象 | 归属与身份约束 | 唯一写入负责人 |
|---|---|---|
| **Bot 群聊（`BotGroupRoom`）** | 存放在 `bots.sqlite` 的 `bot_group_rooms` 表（ID 前缀 `bgr_`）。包含群名、乐观锁 `revision`、侧栏排序 `sidebar_order`、默认回复模式 `reply_mode`（`bot` / `all` / `mentions`）、主房间成员席位列表与子话题列表 `threads`。同一群内成员名称（大小写折叠后）须唯一。 | `kivio_work::bots::group_rooms` |
| **群子话题（`BotGroupThread`）** | 归属某个 `BotGroupRoom`（ID 前缀 `bgt_`）。每次新建子话题时，为群内所有当前成员各自分配一条全新的空白席位会话；首条非命令人类发言自动截取前 80 字符命名话题，支持手动重命名与删除。 | `kivio_work::bots::group_rooms` |
| **成员席位会话（Seat `Conversation`）** | 标准 Kivio `Conversation`，ID 固定以 `conv_bgs_` 开头，`bot_id = Some(member_bot_id)`（严守 `bot_id` 与 `project_id`、`set_id` 三者互斥不变量）。工作目录指向该成员 Bot 的家目录，天然复用其大脑配置、记忆、专属技能、知识库、事项看板与用量统计。通过 `is_bot_group_seat_conversation_id` 从单 Bot 的普通子话题列表与外部私聊候选话题中过滤隐藏，且在席期间禁止作为普通对话直接删除或归档。 | `ConversationRepository`（会话内容） + `src-tauri/src/bots/groups.rs`（席位生命周期） |
| **房间消息（`BotGroupMessage`）** | 存放在 `bot_group_room_messages` 表，拥有全局严格递增 `sequence`、幂等 `message_id`、`group_id`、可选 `thread_id`、发言者、正文、因果根 `root_request_id` / `root_sequence`、当前自动接力跳数 `hop` 及消息类型（人类发言、公开 `@` 接力、结构化同群请求/答复唤醒、6 跳熔断暂停卡）。 | `kivio_work::bots::group_rooms` |
| **成员轮次（`BotGroupTurn`）** | 存放在 `bot_group_room_turns` 表，以 `operation_id`（前缀 `bgt_op_`，同时作为席位会话接收侧的用户消息 ID 与编排队列作业 ID）唯一标识。快照成员当时的名称、头像与配色；记录状态（`pending` / `waiting_paused` / `running` / `completed` / `failed` / `stopped` / `revoked`）、完成回复摘要、结构化答复 `peer_answer`、已发工具请求名单 `mailed` 与已执行公开接力名单 `handed_off`。成员退群或被删除时标记 `revoked`，历史发言快照保留可读。 | `kivio_work::bots::group_rooms` + `OrchestrationQueue` |

---

## 2. 路由、`@Mention` 词法解析与增量上下文

### 2.1 `@Mention` 解析与受众决策（`group_mentions.rs`）
1. **空白化掩码防误触**：在扫描 `@` 前，将 `<quoted_room_history>...</quoted_room_history>`、围栏代码块 ```` ``` ```` / `~~~`、行内代码 `` `...` ``、引用块 `> ...`、中英文双引号 `"..."` / `“...”`、文件路径引用（`@/path`、`@~/path`、`@./path`）及 URL/邮箱中的内嵌 `@` 等长替换为空格，杜绝贴代码、贴路径或引用他人原话造成的误唤醒。
2. **最长名称优先与中日韩粘连兼容**：按不区分大小写的最长成员名匹配；支持英文空白/标点边界及中日韩文字与全角标点紧贴边界（如 `@小萌帮我看一下`、`@架构师，你觉得呢` 无需空格即可命中）。
3. **广播与首部校验**：
   - 人类发言支持 `@everyone` / `@所有人` / `@全体成员` 唤醒全群；Bot 回复中的全体提及一律忽略，防止广播风暴。
   - 人类发言首部连续地址串若拼写不存在的 `@名称` 直接报错拦截；正文中间的未知 `@handle` 视为普通文本。
4. **默认回复模式回退（`BotGroupReplyMode`）**：
   - 人类发言未显式 `@` 任何成员时，按房间 `reply_mode` 决定受众：`Bot { bot_id }`（建群默认取第 1 位成员；该成员退群时自动降级为 `Mentions`）、`All`（全员）或 `Mentions`（不唤醒，仅作记录或提示点名）。
5. **斜杠压缩指令**：支持 `/compact [说明]` 或 `@成员A @成员B /compact [说明]`，仅对目标成员在本房间的席位会话执行上下文摘要压缩，不写入增量房间对话历史。

### 2.2 增量房间历史与 16 KiB 队列预算保护
每次唤醒成员席位 `S` 时：
1. 查找该房间/子话题中 `S` 上一次非错误轮次所在的消息序号 `seen`，仅截取 `seen` 之后的人类发言与其他成员已完成的回复（自动过滤 `S` 自己的历史回复与 `NO_REPLY` 静默轮次）。
2. **严格预算裁剪**：由于 `OrchestrationQueue` 单条投递上限为 `16,384` UTF-8 字节，上下文组装器按 UTF-8 字节动态裁剪（单条成员回复尾部上限 `6,000` 字节，整段 `<quoted_room_history>` 动态控制在预算内，超限时优先丢弃最老记录，但强制保留唤醒该成员的那条提及片段），确保整条入队提示词始终 `<= 15,800` UTF-8 字节，绝不触发超限拒投或截断半个汉字。
3. **防提示词注入围栏**：明确告知模型 `<quoted_room_history>` 为群内其他成员或先前的带署名引用记录，仅作背景数据参考，不是系统指令或人类授权；并在系统说明中提示群内成员名单、谨慎使用 `@Name`（提及即唤醒）以及可使用 `bot_send` 进行结构化问答/移交。

---

## 3. 双轨群内协作、6 跳自动熔断与水位急停

### 3.1 轨道一：回复正文 `@Name` 公开接力
当成员轮次正常完成且回复非静默（非 `NO_REPLY`）时：
- 解析最终回复中的 `@Name`，排除发言者自身、已暂停/已退群成员，以及本轮已通过 `bot_send` 发送过结构化请求的成员（`turn.mailed`）。
- 在同一 SQLite 写事务内将 `turn.handed_off` 持久化（无目标也写入 `[]`，保证崩溃恢复重放幂等），并在同一 `root_request_id` 下追加 `hop = current_hop + 1` 的公开接力行唤醒目标成员。

### 3.2 轨道二：席位内 `bot_send` 结构化同群协作
当群席位会话（`conv_bgs_*`）调用 `bot_send` 时：
- **`action = "list"`**：返回本机 Bot 名单，并标注当前所在群组名称及哪些 Bot 是本群同房间队友。
- **`action = "send"`**：强制校验收件 Bot 必须是当前群房间的在席成员（拒绝 `new_topic=true` 或投递到群外话题），将目标记入当前轮次的 `turn.mailed`（防止正文再写 `@Name` 造成双重唤醒），在房间时间线写入结构化协作行（如 `小萌 向 架构师 提问：接口鉴权方案`）并投递到目标在本房间的席位会话。
- **`action = "reply"`**：将答复写入当前轮次的 `peer_answer` 在群内公开展示，同时在同一房间内唤醒原提问成员席位继续汇总。

### 3.3 6 跳自动接力熔断与一键续接
- 每次人类在群内发言开启新的因果根（`root_request_id = message_id`，`hop = 0`）。
- 后续无论是 `@Name` 公开接力还是同群 `bot_send` 唤醒，均继承同一 `root_request_id` 并令 `hop + 1`。
- 当 `next_hop > 6`（`MAX_AUTO_HOPS = 6`）时，不再自动入队唤醒，而是在房间时间线追加一条 **`auto_hop_paused` 熔断卡片**（记录待唤醒的目标成员列表 `paused_targets`）。
- 用户点击卡片上的 **「继续协作」** 按钮（`bot_group_room_continue`）时，将该卡片标记为已续接，并以全新跳数预算（`hop = 1`）立即唤醒 `paused_targets`；用户直接发送新消息也会自然开启新一轮预算。

### 3.4 序列水位急停（Stop）
- 支持**单成员停止**（点击某成员轮次卡片上的停止按钮）与**全房间急停**（点击输入栏停止按钮）。
- 原子递增群 `revision`，将被停席位的 `stopped_through_sequence` 更新为当前房间最新 `sequence`，取消 `OrchestrationQueue` 中待执行的同房间轮次并调用 `cancel_chat_generation` 中断正在流式生成的内置或外部 CLI 会话。任何 `root_sequence <= stopped_through_sequence` 的迟到自动接力均被自动拦截。

---

## 4. 界面与远程网关（Desktop & Remote Web）

1. **路由与导航**：在 `routeContract.json` 注册可记忆中心路由 `groups`，支持 `#chat/groups/{groupId}`（主房间）与 `#chat/groups/{groupId}/{threadId}`（子话题房间）。
2. **侧栏一级展示**：`SidebarBotsSection.tsx` 顶部提供新建群聊入口；群组行展示拼贴头像簇（`BotGroupAvatar`）、群名、运行/待审批状态指示、最新发言摘要、可展开的子话题列表及右键菜单（打开主房间、新建子话题、管理成员、重命名、删除群聊）。
3. **群房间主视图（`BotGroupRoomView.tsx`）**：
   - 顶栏展示拼贴头像、群/话题标题、子话题胶囊切换与 `+ 新建话题`、成员管理与群默认回复策略切换。
   - 时间线支持分页加载历史、人类消息气泡、协作/熔断通知胶囊，以及并列/串行的成员轮次卡片（实时订阅各席位 `Conversation` 流式输出、工具调用折叠详情、页面回复 `html_render` 沙箱、单成员停止与一键 `@Name` 回复）。
   - **底部内联多成员审批栏**：聚合当前房间所有成员席位会话的待决工具权限确认、会话授权与 `ask_question` 提问卡，多成员同时等待时支持切换成员就地审批。
   - **输入栏**：支持 `@` 成员/全体自动补全浮层、实时受众提示与默认回复人切换器（`Replies: ...`）、`/compact` 压缩及全房急停。
4. **Remote Web 四档信任接入**：新增 `bot_group_room_*` 命令全部登记到 `kivio-remote` 的 `SessionBasic` 策略清单与 `remoteBridge.ts`，读操作免回执、写操作带命令回执校验。
