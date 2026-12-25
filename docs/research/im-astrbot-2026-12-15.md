# Kivio 消息接入与回复对照记录

2026-12-15，使用 [AstrBot 4.30.4 固定源码](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/pyproject.toml#L1-L4)（`75a617640733798fdd26b0e5218246d2e3fa562a`）对照 Kivio 的 13 个渠道。按消息进入、唤醒、会话选择、投递、失败处理检查。11 个渠道能在该版本的[内置适配器](https://github.com/AstrBotDevs/AstrBot/tree/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources)中找到对应实现。Matrix 和 iMessage 另按协议与本地夹具检查。对照用于判断行为，Kivio 仍由 Rust 网关统一做授权、路由和投递。

## 两条反馈如何复现

- **QQ 首句出现两次**。让第一条气泡已经到达模拟接收端，故意延迟它的回执，在此期间结束模型生成。旧流程会取消等待，最终回复又包含第一句。现在生成结束只阻止新预览，已经在发送的请求仍等适配器回执，最后只补尚未发送的部分。[回归测试所在的路由模块](../../crates/kivio-im/src/router.rs)用截图文字逐个验证 13 种渠道的分段路径。QQ 私聊另测流式消息编辑、数字和字符串回执、超长尾段、明确拒绝与回执不明。
- **Telegram 群里同时提到多人**。分别测试机器人在前、在后、两个机器人、只提其他人、用昵称提及、表情后的 UTF-16 偏移、媒体说明、直接回复机器人。只删对本机器人的提及，保留群友和正文，给模型标明本轮已唤醒。只有提及且无正文的消息等同一人 30 秒内的追问。仅提到别人时遵循原群策略。缺少原始更新，无法判定截图具体命中哪一种情况。[Telegram 的投递范围](https://core.telegram.org/bots/faq#what-messages-will-my-bot-get)还受群权限和隐私模式影响，客户端无法补收平台未推送的消息。

## 共享流程

| 对照点 | Kivio 的处理和保留的差异 |
| --- | --- |
| [遍历提及与引用作者](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/pipeline/waking_check/stage.py#L125-L165) | 按平台提供的身份信息识别本人和其他参与者。正文、引用和广播分别处理。保留白名单、黑名单、群禁用、唤醒前缀、限流和空提及续接。 |
| [会话标识](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/message_session.py#L6-L25) | 保留智能路由的私聊汇入主对话、群聊按外部话题分开。群背景和空提及等待按话题隔离，限流仍按聊天计。独立话题的 `/new` 清除该话题的旧背景与待续接状态。 |
| [流式完成与重复发送](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/pipeline/respond/stage.py#L198-L239) · [分段](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/pipeline/respond/stage.py#L345-L373) | 按每轮实际送达的气泡及流式回执结算。模型结束、用户中断、连接关闭分别处理。避免靠相同文本全局去重，用户再次发送相同问题仍能正常得到回复。 |
| [附件、指令和推送](../../crates/kivio-im/src/router.rs) | 仅有附件且全部下载失败时提示重发，不启动空模型轮次。部分失败时保留正文和收到的附件并标注缺失数量。`/stop` 匹配连接代次、渠道、聊天、话题及发送者，再让 Chat 核对本轮发送标识后中断，模型结束后只停剩余气泡。推送目标留空只使用最近私聊，并重新检查该发送人权限，无合格目标跳过。明确填写的目标继续按配置处理。 |
| [账号切换](../../crates/kivio-im/src/store.rs) · [身份指纹](../../crates/kivio-im/src/credentials.rs) | 更换身份时在同一事务清理旧的外部绑定、上游去重号、游标和待配对码。保留历史对话和已有配置。Telegram 同账号换令牌保留进度。微信同账号重新登录清除旧回复令牌、配对码和同步游标。Slack、KOOK、Matrix、Mattermost 的指纹含令牌，轮换也可能重新建立绑定。 |

## 各渠道的检查结果

| Kivio 实现 | 对照依据 | 修复或验证的场景 |
| --- | --- | --- |
| [QQ 官方](../../crates/kivio-im/src/adapters/qq.rs) | [群消息与引用](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/qqofficial/qqofficial_platform_adapter.py#L897-L1116) · [流式提交](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/qqofficial/qqofficial_message_event.py#L327-L466) | 普通群事件交给群策略，群成员优先用 member_openid。只清理已确认的本人标签，保留其他成员和 103 引用正文。裸 CDN 地址补 HTTPS 后仍验主机。私聊更新同一流，明确拒绝可降级，收尾回执不明时避免整条重发。 |
| [OneBot v11](../../crates/kivio-im/src/adapters/onebot.rs) | [消息段与引用](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/aiocqhttp/aiocqhttp_platform_adapter.py#L320-L425) | CQ 码和数组消息均保留其他成员的提及。用 get_msg 返回的发送者判断是否回复自己，模拟正向 WebSocket 验证引用查询、投递和断线取消。 |
| [Telegram](../../crates/kivio-im/src/adapters/telegram.rs) | [提及、话题和选区](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/telegram/tg_adapter.py#L610-L880) · [媒体组](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/telegram/tg_adapter.py#L926-L1092) · [草稿与编辑](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/telegram/tg_event.py#L676-L922) | 消息号按聊天去重，回复仍保留原始 ID。普通引用与论坛 General 不分叉，话题创建事件不当作引用。引用只取选区及重叠链接。忽略发给别的机器人的命令。新增视频、视频便笺、动画和贴纸处理。相册按发送者、话题和媒体组先合并再判断唤醒，首条消息用于回执。 |
| [飞书 / Lark](../../crates/kivio-im/src/adapters/feishu.rs) | [富文本和引用](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/lark/lark_adapter.py#L153-L354) · [回复接口](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/lark/lark_event.py#L190-L200) · [飞书话题语义](https://open.larksuite.com/document/uAjLw4CM/ukTMukTMukTM/reference/im-v1/message/thread-introduction) | 精确替换成员占位符，保留标题、换行、链接及音视频。引用作者与本机器人身份匹配时可唤醒，包括没有纯文本的卡片。按 thread_id 区分普通引用和话题，话题内文字、卡片、审批、媒体和后续分片用根消息回复接口。无效根 ID 不退到群主时间线。卡片只有明确拒绝才重发纯文本。 |
| [企业微信](../../crates/kivio-im/src/adapters/wecom.rs) | [长连接和回调](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/wecom_ai_bot/wecomai_adapter.py#L515-L636) | 群事件缺群 ID 时拒绝，避免与私聊混用。消息号为空时用请求 ID。验证被动回复只用一次，后续分段走主动发送。 |
| [个人微信](../../crates/kivio-im/src/adapters/wechat.rs) | [iLink 入站](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/weixin_oc/weixin_oc_adapter.py#L1399-L1584) · [输入状态](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/weixin_oc/weixin_oc_adapter.py#L277-L310) | 保留数字或字符串 ID、引用、语音文字，过滤机器人回声。先提交本批消息再推进游标。识别字符串错误码、失效登录和异常回执，保留合法空响应。输入凭据随上下文或 60 秒到期刷新。 |
| [钉钉](../../crates/kivio-im/src/adapters/dingtalk.rs) | [富文本与语音](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/dingtalk/dingtalk_adapter.py#L213-L324) | 保留群友提及和富文本命令，兼容语音别名及文件格式。检查临时回复地址与 OpenAPI 回退，避免超时触发二次发送。 |
| [KOOK](../../crates/kivio-im/src/adapters/kook.rs) | [KMarkdown 与引用](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/kook/kook_adapter.py#L288-L406) | 缺少提及列表时从 KMarkdown 标签识别本人、群友及广播。直接回复机器人可唤醒。 |
| [Discord](../../crates/kivio-im/src/adapters/discord.rs) | [回复类型与作者](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/discord/discord_platform_adapter.py#L365-L397) | 明确回复本机器人即使关闭提醒也可唤醒。普通引用、置顶和其他机器人消息不据此唤醒。 |
| [Slack](../../crates/kivio-im/src/adapters/slack.rs) | [结构化内容](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/slack/slack_adapter.py#L281-L371) · [出站](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/slack/slack_event.py#L245-L366) | 缺少顶层纯文本时从 rich_text 还原顺序、提及和正文。顶层空提及后接受同帖或本频道下一条追问，仅消费一次。保留线程和更新消息的路径。 |
| [Mattermost](../../crates/kivio-im/src/adapters/mattermost.rs) | [用户名匹配](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/mattermost/mattermost_adapter.py#L395-L422) · [发送根 ID](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/mattermost/client.py#L223-L318) | 以完整用户名匹配，避免同前缀误唤醒。顶层帖建立回复根，后续气泡不掉出线程。空提及与 Slack 一样限制追问范围。 |
| [Matrix](../../crates/kivio-im/src/adapters/matrix.rs) | [提及](https://spec.matrix.org/latest/client-server-api/#user-and-room-mentions) · [通知](https://spec.matrix.org/latest/client-server-api/#mnotice) · [线程](https://spec.matrix.org/latest/client-server-api/#threading) | 优先使用 m.mentions，旧格式按完整标识匹配。旧客户端直接回复时向服务器核对作者，不凭用户填写的引用文字唤醒。过滤编辑与自动通知，纯文本发 m.notice。保留线程根及真实引用，不拿兼容旧客户端的备用引用触发对话。 |
| [iMessage](../../crates/kivio-im/src/adapters/imessage.rs) | [本地实现与临时数据库用例](../../crates/kivio-im/src/adapters/imessage.rs) | 带图消息的占位符不再掩盖 attributedBody 中的说明。通过合成数据库检查起始水位、私聊、群聊、附件与自发消息过滤。 |

## 出站图片与其他附件

模拟 QQ 群聊和私聊时，修复前的网关把图片 Markdown 当作文字直接发往 `messages`，跳过了 `files`。另外两个回归用例分别复现纯 ZIP 回复被当成空消息，以及图片生成中的内部标记出现在流式预览中。

[Chat 选取最终回复](../../src-tauri/src/chat/commands/send.rs)后，[IM 路由](../../crates/kivio-im/src/router.rs)按本轮交付的附件发送原件。直接生图、模型原生图片、明确展示的文件和最终答案引用的工具产物都有对应路径。去除匹配的内部链接并保留正文，拒绝把任意文字路径解释为上传指令。用户取消、明确静默、未选中的模型分支、普通读取结果、未交付的草稿均不自动外发。默认共享主对话不会仅凭历史 ID 提取其他轮次的文件。附件部分失败时提示未确认送达的数量，避免盲目重发。

| 平台 | 对照来源 | 实现与检查 |
| --- | --- | --- |
| QQ 官方 | [AstrBot 群聊与私聊](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/qqofficial/qqofficial_message_event.py#L645-L761) · [分片](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/qqofficial/qqofficial_chunked_upload.py#L228-L394) · [腾讯官方 SDK](https://github.com/tencent-connect/qqbot-nodejs/blob/main/src/protocol/api/media-chunked.ts#L146-L166) | 先上传再用 `file_info` 发送类型 7。校验 8×8 PNG 原件和中文 PDF 的文件名、字节、收件范围和顺序。超过 5 MiB 的原件用分片上传，校验顺序、摘要、确认和合并步骤。超过 20 MiB 的图片按文件发送。 |
| OneBot v11 | [AstrBot 消息段](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/aiocqhttp/aiocqhttp_message_event.py#L31-L66) | 图片段与普通文件分别测试。普通文件使用群聊或私聊上传动作，依赖所接桥支持 Base64 文件来源。 |
| Telegram | [AstrBot 消息组件](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/telegram/tg_event.py#L371-L409) · [Bot API](https://core.telegram.org/bots/api#sendphoto) | 发送照片、GIF、视频、音频和文档时保留原话题、引用和说明。大图或媒体格式被明确拒绝时可发原文件，权限拒绝和超时不切换形式重发。 |
| 飞书 / Lark | [AstrBot 图片](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/lark/lark_event.py#L338-L386) · [文件](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/lark/lark_event.py#L857-L899) | 按内容、大小选择图片或文件上传，原话题内使用对应的 key 回复。 |
| 企业微信 | [AstrBot Webhook](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/wecom_ai_bot/wecomai_webhook.py#L114-L165) · [企业微信长连接 SDK](https://github.com/WecomTeam/aibot-node-sdk/blob/main/src/client.ts#L365-L543) | 复用智能机器人 WebSocket。模拟初始化、512 KiB 分片、完成、取回 `media_id`、被动回复和主动发送的逐步回执。 |
| 个人微信 | [AstrBot iLink](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/weixin_oc/weixin_oc_adapter.py#L662-L754) | 校验加密上传、会话令牌、图片与普通文件，MP4 走视频消息。 |
| 钉钉 | [AstrBot 文件发送](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/dingtalk/dingtalk_adapter.py#L883-L971) | 图片和普通文件先上传，再发原生消息。检查 OpenAPI 拒绝和异常回执。 |
| KOOK | [AstrBot 资源类型](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/kook/kook_event.py#L79-L115) | 先上传资源，再按图片、视频、文件发送，覆盖私聊与群聊。 |
| Discord | [AstrBot 文件发送](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/discord/discord_platform_event.py#L393-L419) | multipart 上传携带文件类型、说明和引用，超限文件在本地拒绝。 |
| Slack | [AstrBot 上传](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/slack/slack_event.py#L189-L205) · [Slack 上传接口](https://docs.slack.dev/reference/methods/files.getUploadURLExternal/) | 使用表单申请上传地址，上传文件后在原线程完成分享，核对文件 ID 和分享失败。 |
| Mattermost | [AstrBot 文件客户端](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/mattermost/client.py#L185-L215) | 表单先写 `channel_id` 再传带类型的文件，核对随后在原线程发布的结果。 |
| Matrix | [Matrix 媒体消息](https://spec.matrix.org/latest/client-server-api/#mfile) | 图片、音频、视频和文档使用对应消息类型，保留线程和引用。 |
| iMessage | [本机实现](../../crates/kivio-im/src/adapters/imessage.rs) | 使用本地替身脚本检查文件发送参数、说明的发送顺序和失败处理。临时附件保留 60 秒供 Messages 异步读取，未调用真实发送。 |

## 再次对照与修复（12 月 15 日至 16 日）

本次沿着同一条消息检查平台事件、唤醒、工具输出、回复正文、文件上传和服务端回执。对照固定版本的处理思路，保留 Kivio 的权限与会话规则。

| 场景及对照来源 | 复查结果 |
| --- | --- |
| [AstrBot 工具消息与文件组件](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/astr_agent_runtime/tools/message_tools.py#L215-L377) · [最终回复去重](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/pipeline/respond/stage.py#L205-L240) | [外部 CLI](../../src-tauri/src/app_mcp/client.rs) 的 `send_to_user` 可返回正文、同会话暂存的小文件或两者。只有内置服务成功提交的消息才进入 IM 回复。按清理内部链接后的可见段落去重，保留附件说明。单独的工具回执不会触发回复。 |
| [工具选取](../../src-tauri/src/chat/commands/send.rs) · [链接解析](../../crates/kivio-im/src/format.rs) | `preview` 交付明确展示的文件，`prepare` 要求最终答复选中对应文件。链接按正文顺序选取，代码片段或网页参数里的编号不会触发外发。仅用本地链接匹配登记过的文件，拒绝凭路径读取任意文件。读取旧图后再请求展示也要通过会话检查，主对话不回发历史 ID。相同数据以不同文件名交付时各发一份。 |
| [QQ 首帧及收尾](../../crates/kivio-im/src/adapters/qq.rs) · [企业微信等待回执](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/wecom_ai_bot/wecomai_long_connection.py#L174-L191) | QQ 首帧回执不明或缺少消息 ID 时保留预览前缀，最终只补剩余正文。收尾收到 408 或服务端错误时不再重发整条消息。企微普通文字、主动推送、流式帧、审批和附件等待对应回执。预览超时后停止更新，只在原流上尝试一次收尾，迟到的回执不能证明收尾成功。明确拒绝和未确认送达分别处理。 |
| [Telegram 相册](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/telegram/tg_adapter.py#L1008-L1038) · [实况照片](https://core.telegram.org/bots/api#livephoto) | 批尾相册增长时继续等待，保留最后一条才出现的提及。保留实况照片的静态图与动态文件。邮箱和带 `@` 的路径不再误判成提及或发给其他机器人的指令。 |
| [Slack Connect 文件](https://docs.slack.dev/reference/objects/file-object/#slack-connect-files) · [Discord](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/discord/discord_platform_adapter.py#L365-L397) · [Mattermost](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/mattermost/mattermost_adapter.py#L387-L445) | Slack Connect 在准入后按文件 ID 获取受限元数据，核验 ID 和下载地址。三平台群内仅提及机器人和同伴时都等同一发送者续接，有正文、引用或附件时保留上下文。Matrix 单独检查完整机器人地址后的指令和空提及。 |
| [OneBot 原生文件](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/aiocqhttp/aiocqhttp_platform_adapter.py#L271-L312) · [KOOK 卡片](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/kook/kook_adapter.py#L411-L483) · [语音](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/kook/kook_client.py#L517-L543) | OneBot 区分文件编号与文件名，按私聊或群聊请求下载地址并保留视频。KOOK 支持卡片正文、成员提及、广播、图片、文件和音视频，语音链接按所属消息获取。 |
| [微信媒体](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/weixin_oc/weixin_oc_adapter.py#L769-L790) · [企微消息类型](https://unpkg.com/@wecom/aibot-node-sdk@1.0.7/dist/types/message.d.ts) · [飞书引用](https://github.com/AstrBotDevs/AstrBot/blob/75a617640733798fdd26b0e5218246d2e3fa562a/astrbot/core/platform/sources/lark/lark_adapter.py#L481-L488) · [钉钉单聊回执](https://unpkg.com/@alicloud/dingtalk@2.2.59/src/robot_1_0/client.ts) | 微信支持受信任 CDN 完整地址和未加密图片。微信、企微、飞书补充引用消息中的媒体或文件信息，当前消息有自身附件时优先使用。企微恢复文件名，飞书使用原消息 ID 获取资源。钉钉识别单聊收件人被过滤或限流。iMessage 复核本地数据库与附件用例，本次未改动其发送逻辑。 |

## 图片和附件收发专项（12 月 16 日）

共享处理见[下载与文件名](../../crates/kivio-im/src/adapters/mod.rs)、[聊天附件持久化](../../src-tauri/src/chat/attachments.rs)和[发送路由](../../crates/kivio-im/src/router.rs)。下载后用文件头识别常见图片、PDF、AMR 和 WAV，结合声明的类型和原文件名修正后缀。收件箱使用唯一名称，限制 UTF-8 字节数并为对话存储的额外前缀预留空间。外发时按原始字节与交付文件名去重。原件缺失时不拿缩略图代替。

| 验证范围 | 核对内容 |
| --- | --- |
| 文件格式与存储 | PNG、JPEG、GIF、WebP、BMP 编码后以无后缀、通用或错误后缀入站。对照聊天层识别的类型和预览原始数据。PDF 覆盖同名不同内容。另有 ZIP、带 Office 文档条目的压缩包、AMR、M4A、MP4 的文件名与字节检查。音视频样本用于检查传输，未验证播放。 |
| 收到后再发送 | `received_files_survive_chat_persistence_and_qq_delivery_with_partial_failure` 将图片、PDF 存入测试聊天，删除测试收件箱副本，仅用对话中保留的原件发送。模拟图片消息被拒，检查 PDF 仍被上传并发送，提示只计一件失败。检查请求体中的文件内容、消息类型和文档名称。 |
| QQ 官方、OneBot、KOOK | QQ 私聊与群聊检查图片、文件、分片上传、明确拒绝和缺少消息 ID。原消息与引用中指向同一地址的附件去重。OneBot 检查群文件、私聊文件、原文件名和同一会话内的引用。KOOK 检查图片、文件、卡片、引用和无效资源地址。 |
| 微信、企微、飞书、钉钉 | 微信测试加密上传、下载后解密和文件长度检查。企微核对解密后的图片格式、文件名和分片回执。飞书核对引用 GIF、PDF、上传内容与消息 ID。钉钉使用回调提供的机器人编号，支持两种下载响应结构，下载文件时不向 CDN 转交机器人令牌。 |
| Telegram、Discord、Slack | [Telegram](https://core.telegram.org/bots/api#senddocument) 检查最大尺寸照片、相册、引用选区、文件长度、话题及缺失回执。[Discord](https://docs.discord.com/developers/resources/message#create-message) 校验返回消息确实含附件，公开 CDN 请求不带 Bot 凭据。[Slack](https://docs.slack.dev/reference/methods/files.completeUploadExternal/) 检查私有下载授权、跨组织文件、线程归属、上传后分享的文件 ID。 |
| Matrix、Mattermost、iMessage | [Matrix](https://spec.matrix.org/latest/client-server-api/#put_matrixclientv3roomsroomidsendeventtypetxnid) 核对原消息媒体和最终事件编号，Mattermost 核对帖子附带的文件编号。macOS 使用临时 SQLite、模拟文件及本地脚本替身验证收件、文件和说明的顺序、失败停止、空文件和超限拒绝。 |
| 异常处理 | 包含 HTTP 206 部分响应、没有 Content-Length 的流式响应超限、下载返回 HTML 或 JSON 错误内容、失效地址、空文件、文件缺失和上传后缺少最终消息凭据。独立的 HTML 与 JSON 文档仍可接收。对结果不明的发送不盲目重发。 |

## 验证边界

对照按固定提交阅读源码和用例，未复制上游实现，也未在真实群内进行两个 Bot 的对发测试。验证使用 Kivio 的 Rust 测试入口、本地模拟 HTTP/WebSocket、临时 SQLite 和受控延迟回执。未访问真实 Messages 数据、使用生产凭据或发送外部消息。

- Telegram 按 [getUpdates 的确认语义](https://core.telegram.org/bots/api#getupdates)暂留批尾相册，每 500 ms 重读一次。最后一个更新 ID 不再变化或从相册开始已积累 10 条更新时放行。其后抵达的成员仍可能拆开。只处理平台实际投递的更新。
- 若上游收到了首包却丢失回执，客户端无法从超时判断是否已展示。QQ 私聊没有可用流 ID 时无法编辑原预览。为降低重发概率，此时只补发与预览不重叠的尾段，未送达的预览可能缺失。iLink 缺少所有稳定消息标识时不能可靠识别重投。Discord 未提供引用作者时不凭正文猜身份。QQ 支持随引用消息提供的附件，不递归拉取更早的引用链。
- 默认智能路由仍共享 Bot 私聊主对话。不同用户需隔离私聊历史时，使用「按外部会话独立子话题」。已明确设置的白名单和主动推送目标随渠道保留，更换账号时需核对这些设置。

## 复现和检查

图片和附件专项在修改前运行 282 项 IM 测试，23 项在目标断言处失败，259 项通过。修复后逐项核对了这 23 个用例。完整 296 项 IM 测试在 macOS 上连续 5 次通过，加上 164 项相关后端测试共 460 项通过，覆盖附件持久化、视觉输入、大图缩放、EXIF 旋转、透明背景、外部 CLI 和定时任务等。前端 12 个测试文件共 376 项通过，另通过 21 项架构检查、工程约束、Rust 格式与差异空白检查。Rust 按子串筛选，统计时排除同时匹配 `im::` 的 4 个 `desktop_pet::sim::` 测试，重复运行不计入用例总数。

再次复查时，加入或加强用例后先在修复前的实现上复现了 18 个失败用例，涵盖跨平台文件收发、群聊寻址、相册和重复发送。一个缺陷可能触发多条断言。随后补测企微服务端回执、QQ 首帧丢失、共享主对话的历史附件隔离和停止后不再发送提问。

最终在 macOS 上通过 402 项后端测试，其中 263 项属于 IM 模块。另有 14 项关键回归连续复跑 5 次通过。前端 8 个文件的 362 项测试、21 项架构检查及工程约束、Rust 格式、ESLint、TypeScript 与差异空白检查通过。CLI 的文件暂存、会话撤销与纯附件回复在本机单测中验证。完整的 ACP 进程夹具仅在 Windows 编译，本次未执行。各轮统计有交集，不累加。

前一次接入和回复检查覆盖 218 项 IM 后端测试、14 项子任务和定时任务相关测试。第一次附件专项与相关回归共 360 项后端测试通过，包含 233 项 IM 测试。另将 QQ 原图和文档、纯附件、内部标记、分片重定向和 Telegram 话题附件这 5 个场景连续复跑 5 次，均通过。设置及 Bot 界面的 84 项测试和 21 项架构测试通过。Rust 格式、架构边界、工程约束、ESLint、TypeScript 和差异空白检查均通过。Rust 编译仍有仓库现存的依赖、弃用和链接器警告。本次未运行全仓测试或打包应用。

首轮在对照前的实现上加入或加强测试，208 项中 36 项失败。修复这些用例后，第二轮 215 项中出现 6 个新增失败，分别覆盖飞书话题识别和发送、Telegram 相册、附件全部失败、同帖空提及续接、推送目标选择。随后单独扩展了飞书和 Matrix 的引用测试，在修改前均复现漏唤醒。各轮有重叠，数字按测试用例统计。

```bash
cargo test --locked --config profile.test.package.kivio.debug=0 --config profile.test.package.kivio.opt-level=0 --manifest-path src-tauri/Cargo.toml --lib -- im:: chat::commands::send:: chat::commands::reply:: chat::artifacts:: chat::attachments:: chat::tool_output:: mcp::native_registry::tests::present_artifacts bots::connector:: scheduled_tasks::tests:: kivio_user_messages_are_saved_with_or_without_an_acp_receipt app_mcp::client:: chat::commands::external_reply:: chat::stream_journal:: chat::vision:: chat::image_prep:: chat::image_generation::tests::externalize external_agents::attachments:: --skip desktop_pet::sim::
rustfmt --edition 2021 --check src-tauri/src/im/mod.rs
rustfmt --edition 2021 --check --config skip_children=true src-tauri/src/chat/{artifacts.rs,attachments.rs,commands.rs,commands/send.rs,commands/direct_image.rs} src-tauri/src/app_mcp/client.rs src-tauri/src/external_agents/run_regression_tests.rs
npm test -- src/settings/im src/chat/bots src/chat/ChatAttachments.test.tsx src/chat/GeneratedFileArtifacts.test.tsx src/chat/MessageList.artifactReferences.test.tsx src/chat/artifactPresentation.test.ts src/chat/artifactReferences.test.ts src/chat/attachmentPreview.test.ts src/chat/ToolCallBlock.test.tsx --maxWorkers=2 --minWorkers=1
npm run architecture:check
npm run lint
npx tsc --noEmit
```
