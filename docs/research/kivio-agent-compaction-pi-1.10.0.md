# Kivio Agent 的 GPT 上下文压缩与 Pi 1.10.0 对照

对照基线为 Kivio Desktop `v4.0.8` 和 [Pi 1.10.0](https://github.com/earendil-works/pi/tree/v1.10.0/packages/coding-agent)。下文讨论内置 Kivio Agent。外部 Pi CLI 自行管理会话，Kivio 只接收它的 RPC 事件。

## 从哪里开始读代码

| 入口 | 决策位置 | 保存和继续方式 |
| --- | --- | --- |
| 内置 Agent 手动压缩 | [chat_compress_context](../../src-tauri/src/chat/commands/context.rs) 获取会话使用权，重新读取当前分支，通过 `compress_conversation_context` 构造摘要 | 按主模型窗口复核压缩后的历史。摘要和保留内容一起写入，保存前比对会话版本。未缩短时跳过，取消时保持原历史 |
| 发送前和工具轮之间 | [compact_send_view](../../crates/kivio-agent-sdk/src/agent/compaction.rs) 调用[桌面上下文策略](../../src-tauri/src/chat/context_policy.rs)，计入本次启用的工具定义 | 自动摘要需缩短请求并使估算占用降到触发阈值的 90% 以内。保存候选分支后清除旧用量，再检查新插入的消息 |
| GPT 请求返回超窗 | [stream_with_context_recovery](../../crates/kivio-agent-sdk/src/agent/recovery.rs) 允许低于预估触发阈值时强制压缩。工具已执行时由[回答生成逻辑](../../crates/kivio-agent-sdk/src/agent/synthesis.rs) 继承本步剩余重试次数 | 只在历史发生变化或可移除工具定义时重试。失败后按[错误类型](../../src-tauri/src/chat/recovery_policy.rs) 展示原因 |
| 外部 Pi | [Pi RPC 事件处理](../../src-tauri/src/external_agents/session/pi_rpc.rs) 区分独立压缩和运行中的自动压缩 | 独立压缩等待命令回应和已开始的压缩结束。正常运行仍等待本轮结束，避免上一轮迟到的事件提前结束新一轮 |

手动与自动入口共用 [SDK 摘要规划器](../../crates/kivio-agent-sdk/src/context/summary.rs)。主模型决定能保留哪些消息，摘要模型决定每批能处理多少内容。比如主模型只有 12,000 token、摘要模型有 200,000 token 时，摘要模型可以一次读完旧历史，主请求仍需在 12,000 token 内容纳系统指令、工具定义、摘要、近期输入和输出预留。

## 为什么旧版会显示“压缩后重试仍失败”

发版代码的 [RecoveryPolicy](https://github.com/kivio-app/kivio/blob/v4.0.8/src-tauri/src/chat/recovery_policy.rs) 把不同结果映射到同一段文案。仅凭这条提示无法判断摘要是否生成、是否已保存、GPT 是否收到重试。可区分的路径如下。

| 路径 | 发生了什么 | 当前处理 |
| --- | --- | --- |
| 发送前拦截 | 本地估算已超过硬上限，摘要失败或保留内容仍太大 | 不发送已知过大的原请求。区分摘要服务失败和主请求放不下 |
| 连续工具调用 | 压缩后很快又达到提前压缩阈值，连续多次后本地直接中止 | 反复达到提前阈值时暂停主动压缩。只要未超过硬上限，仍可正常发送，供应商明确拒绝后仍可触发恢复 |
| 主请求超窗 | GPT 或网关明确拒绝，或流式终态报告超窗 | 丢弃失败尝试的残文。历史能缩短时压缩后重试一次，工具已经执行时保留结果 |
| 摘要超窗 | 主模型和摘要模型的窗口、分词或网关限制不同 | 只缩小当前摘要的分批预算，保留先前覆盖的内容。所有片段处理完成后再提交 |
| 重试返回其他错误 | 第二次调用被拒、限流、无内容或中断 | 展示实际失败类型。单独的输出上限、限流和无关的参数错误不会因出现 context 字样触发压缩 |
| 手动压缩后点重试 | 原提问仍在，末尾仅增加了压缩记录与界面错误提示 | 继续使用压缩后的分支。编辑提问、已有真实回复、工具执行或重置时沿用原有回退规则 |

## 各层职责

| 环节 | Pi 1.10.0 | Kivio 当前实现 |
| --- | --- | --- |
| 触发和计量 | [压缩准备](https://github.com/earendil-works/pi/blob/v1.10.0/packages/coding-agent/src/core/compaction/compaction.ts) 默认预留 16,384 token，近期保留目标为 20,000。结合有效调用用量和后续消息估算 | [BudgetState](../../crates/kivio-agent-sdk/src/context/policy.rs) 区分提前压缩、硬上限与供应商拒绝。按实际主模型和当前有效分支取用量，估算含图片、工具定义、系统提示。小窗口按可用空间缩小保留量 |
| 切分 | 可在用户或助手消息处切分，避免拆开工具调用与结果。跨轮时单独概括本轮前缀 | [摘要规划](../../crates/kivio-agent-sdk/src/context/summary.rs) 按历史条目选范围，一个条目可以投影成多条请求消息。新提问与上一条普通回答分开，保留连续用户输入与工具配对。轮内切分时在同一个摘要任务里明确要求保留原目标和进度 |
| 摘要输入 | [序列化](https://github.com/earendil-works/pi/blob/v1.10.0/packages/coding-agent/src/core/compaction/utils.ts) 使用专用指令和历史文本，限制工具结果长度，单独更新旧摘要 | 摘要只接收专用系统指令和一条历史文本。去掉旧摘要的续聊指令，不携带可执行工具、原生推理、签名或图片二进制。为保留 [#62 的完整覆盖约束](context-overflow-recovery-2026-10-12.md)，超长工具参数和结果按 UTF-8 边界分批处理 |
| 执行和恢复 | [AgentSession](https://github.com/earendil-works/pi/blob/v1.10.0/packages/coding-agent/src/core/agent-session.ts) 识别超窗和可恢复的长度终止，隔离失败尝试，限制恢复次数 | [模型协议](../../crates/kivio-agent-sdk/src/model/error.rs) 归类 HTTP 和流式错误。[Agent 循环](../../crates/kivio-agent-sdk/src/agent/recovery.rs) 共享一次上下文恢复机会，跨工具规划和最终回答传递。传输层只负责临时网络错误，摘要流重连受设置约束 |
| 提交和恢复 | [会话投影](https://github.com/earendil-works/pi/blob/v1.10.0/packages/coding-agent/src/core/session-manager.ts) 从分支和最近一次压缩构造上下文 | [SessionHistory](../../crates/kivio-agent-sdk/src/agent/session_history.rs) 保存原始事实和替换范围。[桌面会话](../../src-tauri/src/chat/session_history.rs) 维护界面绑定。[提交流程](../../crates/kivio-agent-sdk/src/agent/compaction.rs) 先保存原历史，再保存候选分支，成功后发布完成事件。纯界面错误提示不写入下一轮模型历史 |

## 哪些重试能解决问题

Pi 在[准备摘要](https://github.com/earendil-works/pi/blob/v1.10.0/packages/coding-agent/src/core/compaction/compaction.ts)时检查分支末尾是否刚完成压缩。Kivio 手动入口也检查当前分支。如果切换到较小窗口后原有历史超出新预算，仍可重新选取范围。自动恢复则检查这次请求是否实际变小，避免重复提交同一份已拒绝的内容。

| 模拟故障 | 处理和验证 |
| --- | --- |
| HTTP 429 或 503 包装明确的 `context_length_exceeded` | [桌面传输层](../../src-tauri/src/api.rs) 将错误交回上下文策略。重复发送和切换密钥都不能缩短输入。429 携带有歧义的 `request_too_large` 或每分钟用量限制时，按限流处理 |
| 兼容网关以普通结束原因包裹原生超窗码，或省略 Responses 的 `status` | [Chat Completions](../../crates/kivio-agent-sdk/src/model/openai.rs) 检查 `native_finish_reason`。[Responses](../../crates/kivio-agent-sdk/src/model/responses.rs) 同时检查事件类型、响应状态和 `incomplete_details`，防止接收半份摘要 |
| 32 个工具结果各含 3,000 个中文字符，摘要窗口为 8,192 token | 原切分器第一批只发送标头，64 批仍未完成。现在只向后半批中的消息分隔处回退，找不到合适位置就使用已校验的 UTF-8 边界。[合成测试](../../crates/kivio-agent-sdk/src/context/summary.rs) 断言全部 96,000 个字符在少于 64 批内处理完毕 |
| 一条短提问后工具返回大量文本，实际网关在本地保留目标以内拒绝 | 可保留提问和运行环境，单独概括完整工具轮。恢复时生成精简请求会排除运行环境、Bot 说明、工作流提示和工具附加消息，避免把它们误当作用户提问 |
| 压缩后唯一一次重试仍为空、过早截断或被取消 | 终止当前恢复，保留已完成的工具记录。空回复不能重置本步重试次数，提前截断的兜底回答不能作为完整回答写入历史 |

## 回归边界

验证使用合成历史、回环 HTTP 服务与模拟 SSE 事件。可在 [桌面循环测试](../../src-tauri/src/chat/agent/loop_tests.rs) 中检查实际发出的请求体，在 [SDK 恢复测试](../../crates/kivio-agent-sdk/tests/planning_recovery.rs) 中检查保存和重放的历史。

- 主模型窗口 12,000，摘要模型窗口 200,000。主请求保留原系统指令、最新问题和可容纳的近期消息，已摘要的旧回答不回流。
- Responses 的 `response.failed` 和 `response.incomplete` 各验证原请求、独立摘要、恢复请求三步。摘要只含历史文本，工具只在主请求里可用，最新问题在恢复请求中出现一次。
- 摘要中途断流、鉴权失败、取消或内容截断时，半份摘要不能覆盖会话。有效历史持续保留，重试不重复执行已有工具。
- 一次工具调用返回超长文本和待查看图片时，可将调用与文本结果一起概括，保留后续图片供主模型查看。如果必要内容连最小摘要都放不下，自动压缩跳过该次摘要请求。
- 手动压缩与回复同秒、同一轮连续压缩、重开会话和重试都要验证当前投影。清空上下文前的内容不参与后续摘要。

这些用例无法确定某一次线上失败的具体原因。实际网关还可能限制请求字节数或提供更小的模型窗口。如果最新输入、系统指令和必要工具本身超过可用空间，压缩历史无法消除该限制。
