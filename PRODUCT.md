# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

此字段表示 React WebView 界面的设计平台，不表示提供云端托管的浏览器 SaaS 产品。Kivio Desktop 是面向 macOS（Apple Silicon）与 Windows 10/11 的 Tauri 2 桌面应用（可选开启本机宿主机承载的远程网页控制面与移动端 PWA 适配）；现有代码使用 React、TypeScript、Vite 与 Rust。

## Users

- 开发者与技术用户：在项目和工作目录中使用内置 Agent、工具、子代理及本机外部 CLI 代理完成开发与协作工作，或通过独立无头宿主与多设备工作台远程调度任务。
- 知识工作者与日常协作者：使用数字员工（Bots）、消息渠道（IM）、知识库、定时/自动化任务处理资料，并按需借助可选的桌面屏幕辅助工具进行翻译与视觉问答。

## Product Purpose

以统一 AI Agent 工作台为核心，在桌面与无头双宿主中承载内置运行时、本机外部编码 CLI 编排、数字员工（Bots）与多平台消息渠道、定时与自动化工作流；桌面端另附带可选的翻译、截图 OCR 与 Lens 屏幕辅助工具。

产品成功意味着用户可以在一致的工作台中使用所选运行时完成任务，并在需要时自然地从屏幕辅助工具或外部消息渠道进入相关对话，不必把日常工作拆成互不相连的工具。

## Positioning

统一 AI Agent 与多 CLI 编排工作台是产品的首要定位。Kivio 将纯 Rust 内置 Agent、只读研究运行时 Kivio Chat、本机外部 CLI 代理与数字员工协作纳入同一工作台，并保留可选的桌面翻译、OCR 与 Lens 辅助能力。该描述是现有机制，不构成市场唯一性、性能领先或效果保证。

## Operating Context

- 桌面版常驻托盘，默认绑定主窗口开关热键；屏幕辅助工具（翻译、截图标注与 Lens）热键默认留空，按需配置；独立无头宿主 `kivio up` 可直接提供远程网页与控制面，无需图形界面。
- 首次使用完成供应商与热键引导；macOS 屏幕相关功能需要相应的辅助功能与屏幕录制权限。
- 用户选择并配置模型供应商；已有外部 CLI 代理的可用性取决于本机安装情况。
- Lens 冻结屏幕后支持框选提问与标注，并可将对话交回客户端。
- 项目带根目录；原生会话续聊保持原 CLI 与原工作目录的绑定。
- 开发入口：`npm run dev` 启动桌面应用，`npm run dev:ui` 在端口 5713 启动 Vite 前端。浏览器前端预览不能代替系统权限、原生窗口、托盘、热键与 CLI 集成的桌面验证。

## Capabilities and Constraints

- 聊天支持工具循环、子代理、Skills、MCP、知识库、附件与多模型回答；内置运行时与外部 CLI 代理具有不同的能力与历史所有权，不将它们视为可任意互换的后端。
- 屏幕辅助工具包含快速翻译、选中翻译、截图 OCR 翻译、替换翻译与 Lens（桌面端可选能力）；OCR 使用系统引擎或可选的 RapidOCR 离线包。
- 客户端还包含数字员工（Bots）、面向 Bot 的 13 大平台消息渠道（飞书、企业微信、个人微信、QQ 官方与 OneBot 个人号、Telegram、钉钉、Discord、Slack、KOOK、Mattermost、Matrix、macOS iMessage，全部免公网 IP 接入，支持本地文转图、实时分段、语音转文字与群聊上下文）、笔记、定时任务、自动化、媒体生成、插件及连接器等已有能力。
- 无需 Kivio 账号；设置、对话、知识库、笔记及敏感凭据均保存在本机应用数据目录（凭据采用私有 JSON 文件与 `0700`/`0600` 权限，严禁使用系统钥匙串），无遥测。模型请求发往用户配置的供应商；本机保存不等于模型处理全程离线。
- 供应商可按用途与对话配置；API Key 可留空时直接请求所配置地址，不伪造认证成功；OAuth 仍需登录。
- 数据所有权与领域命名以 `CONTEXT.md` 为准：使用“外部 CLI 代理”“内置运行时”“原生会话”“会话绑定”“工作目录”“集”“项目”等既有术语。导入用于显示历史并建立绑定，不转移原生会话的所有权；续聊由原 CLI 承担。
- 定时任务向绑定对话发送消息；自动化运行独立的节点工作流，两者不是同一能力。
- 工程约束继续由 `docs/engineering-standards.md` 及适用的领域 ADR 维护；此档案不建立平行工程规范。

## Brand Commitments

- 保留现有名称 Kivio / Kivio Desktop 与真实产品术语。
- 已有品牌资产：`public/icon.png`、`public/logo-mark.png`。
- 本次初始化不决定或替换视觉风格、配色、字体、组件与页面概念；既有界面仍是后续局部改进的视觉依据。

## Evidence on Hand

- `README.md`、`README.en.md`：产品介绍、功能、系统要求、安装与使用说明。
- `CONTEXT.md`：领域术语及会话、项目、Bot、消息渠道（IM）、定时任务与自动化的语义。
- `docs/im-channels.md`：消息渠道（IM Gateway）架构、13 大平台协议能力、对话化路由与本地凭据隔离说明。
- `docs/screenshots/chat-client.png`、`docs/screenshots/settings.png`、`docs/screenshots/screenshot-translation.png`、`docs/screenshots/lens-formula-extraction.gif`：现有产品展示素材；不假定这些素材与当前界面逐像素一致。
- `docs/releases/`（当前至 `v4.0.9`）：已有版本记录。
- `LICENSE`：现有 MIT 许可依据。
- 本次未确认客户评价、量化效率提升、竞争排名或性能基准；后续设计不得将其编造成证明材料。

## Product Principles

1. 统一工作台优先：不同运行时共享一致的聊天体验，同时明确其真实能力、限制与历史所有权。
2. 核心工作流与辅助能力分层：内置 Agent、多 CLI 编排、Bots 与自动化为核心主干；翻译、OCR 与 Lens 作为可选桌面辅助能力维护。
3. 用户掌控供应商与本机数据：不引入未经确认的账号依赖、遥测或中转承诺。
4. 尊重现有工作连续性：项目、工作目录、会话绑定与正在执行的任务遵循既有语义，不以界面简化掩盖数据或状态变化。

## Open Decisions

- 尚未确认产品级无障碍合规标准或额外的用户群体需求；不宣称已满足某个认证标准。
- 尚未确认量化产品成功指标或特定竞品对比结论。
