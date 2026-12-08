<div align="center">

<img src="public/icon.png" width="120" height="120" alt="Zkivio">

# Zkivio

### Kivio 二次开发增强版 · 屏幕级 AI 助手

[![Release](https://img.shields.io/github/v/release/zhengyang3552/Zkivio?style=flat-square&color=4f46e5&label=release)](https://github.com/zhengyang3552/Zkivio/releases/latest)
[![Platform](https://img.shields.io/badge/platform-Linux-blue?style=flat-square)](https://github.com/zhengyang3552/Zkivio/releases)
[![Upstream](https://img.shields.io/badge/upstream-ZMGID%2Fkivio-8b5cf6?style=flat-square)](https://github.com/ZMGID/kivio)
[![Tauri](https://img.shields.io/badge/built%20with-Tauri%202-orange?style=flat-square)](https://tauri.app/)
[![Downloads](https://img.shields.io/github/downloads/zhengyang3552/Zkivio/total?style=flat-square)](https://github.com/zhengyang3552/Zkivio/releases/latest)
[![License](https://img.shields.io/badge/license-GPL--3.0-blue?style=flat-square)](LICENSE)

**中文** · [English](README.en.md) · [更新日志](https://github.com/zhengyang3552/Zkivio/releases)

[下载](https://github.com/zhengyang3552/Zkivio/releases/latest) · [功能](#功能) · [与上游的关系](#与上游的关系) · [帮助](#帮助) · QQ 群 **1104450740**

<img src="docs/screenshots/qq-group.png" width="220" alt="Zkivio QQ 群 1104450740">

</div>

常驻托盘。热键翻译输入、选中文字或屏幕内容，框选后直接问 AI。打开客户端则是完整 Agent：工具、子代理、Skills、MCP、知识库、多模型并排。

自带 Key，无账号、无中转；数据只留本机，无遥测。

## 与上游的关系

Zkivio 是 [Kivio](https://github.com/ZMGID/kivio) 的**二次开发（增强）版**，由社区独立维护，**不是上游官方发行版**。

- **代码基线** — 来自上游 `main`（当前 v4.0.6，`9eaf091d`）。上游的通用修复与功能通过定期合并 `upstream/main` 进入本仓库；平台适配与打包相关改动只在这里维护。
- **应用标识** — 应用内名称仍是 **Kivio Desktop**，应用标识 `com.zmair.kivio` 与上游一致，配置、对话与技能目录可以直接沿用，升级不需要迁移。
- **反馈渠道** — 本仓库的问题请提到 [Zkivio Issues](https://github.com/zhengyang3552/Zkivio/issues)，不要提到上游仓库。

### 本仓库维护的增强

- **桌面集成** — Wayland 全局热键与截图（xdg-desktop-portal）、X11 直连、选中文本翻译读 PRIMARY selection
- **发行版打包** — `.deb` / Arch `.pkg.tar.zst` / AppImage / Nix / 便携 `tar.gz`，系统包统一装到 `/opt/kivio-desktop`
- **apt 源** — GitHub Pages 托管，配置一次后 `apt upgrade` 自动升级
- **平台侧修复** — 离线 OCR 的 `tar.gz` 解包路径、Wayland 权限页接入、按平台区分的运行时体积断言等

## 为什么用 Kivio

屏幕上的字、框选的画面、本机已装的编码 CLI，不必拆成三套软件。Kivio 把它们收进同一个托盘应用：热键随时呼出，对话走你自己的供应商。

- **一个循环，多种宿主** — 内置 Agent、只读研究用的 Kivio Chat、以及本机外部 CLI（Claude Code、Codex、Cursor、OpenCode、Gemini、Kimi、Pi、Hermes、Grok、DeepSeekRuntime），共用同一套聊天界面
- **屏幕级工具** — 快速翻译、选中翻译、截图翻译、替换翻译（译文画回原位置）；Lens 冻结屏幕后提问、标注，并可把对话交回客户端
- **自带 Key** — OpenAI Chat Completions / Responses、Anthropic、Gemini、Grok（xAI Responses）；翻译、截图、Lens、每条对话可各用不同模型
- **扩展** — Skills、MCP、知识库、子代理、插件、连接器；右侧 Dock 带文件树、Git 与终端
- **三端发布** — macOS（Apple Silicon）、Windows 10 / 11、Linux（x86_64，.deb / Arch / AppImage / Nix / 便携包），Tauri 2 原生应用

## 截图

| 聊天客户端 | 设置 |
| :--------: | :--: |
| ![聊天客户端](docs/screenshots/chat-client.png) | ![设置](docs/screenshots/settings.png) |

<p align="center">
  <img src="docs/screenshots/lens-formula-extraction.gif" width="760" alt="Lens 公式提取">
</p>

<p align="center">
  <img src="docs/screenshots/screenshot-translation.png" width="760" alt="截图翻译">
</p>

## 功能

完整记录见 [Releases](https://github.com/zhengyang3552/Zkivio/releases) · 当前版本说明：[v4.0.6](docs/releases/v4.0.6.md)

### 聊天与 Agent

- 工具循环、子代理、Skills、MCP、知识库、附件；一问多模型对比
- 三种运行时：Kivio Agent（完整工具）、Kivio Chat（检索 / 抓取 / 知识库等只读能力）、外部 CLI
- 对话可交给本机已装的 Claude Code、Codex、Cursor、OpenCode、Gemini、Kimi、Pi、Hermes、Grok 或 DeepSeekRuntime
- 可从本机 CLI 导入原生会话（钉在原 CLI 与原工作目录上续聊）
- 媒体站：生成图片与视频；视频结果和创作记录详情在播放前加载首帧画面，不自动播放
- 聊天 SVG 渐进预览：`svg` 代码块和以 SVG 为根的纯 `html` 图形在生成中逐步显示；可切换源码，标签、属性或字符实体未完成时保留已有画面，包括 Markdown 补入末尾换行的情况。普通 HTML 页面仍在生成结束后隔离预览

### 翻译与 Lens

- 快速翻译、选中翻译、截图 OCR 翻译、替换翻译
- Lens：热键冻结屏幕，框选后提问，可画箭头 / 矩形 / 马赛克，可把对话交回客户端
- OCR：云端视觉模型（默认）或可选 RapidOCR 离线包（完全离线，PP-OCRv6 medium，50 种语言）

### 系统

- 全局热键（可改、带冲突检测）、托盘常驻、浅色 / 深色
- 用量统计、生命周期钩子、可选聊天窗口保活（关闭后隐藏而不是销毁）
- Wayland 全局热键与截图经 xdg-desktop-portal（GNOME / KDE 通常已带）；X11 直接可用
- 电脑操控：同一窗口内切换页面保留安装 / 更新进度；后台完成后刷新工具状态，失败提示保留并允许重试
- 页面任务：技能与插件安装、模型下载、媒体提交、原生会话导入、对话库批量处理及归档 / 删除 / 导出在同一窗口内持续执行；返回可查看进度、结果或失败提示，同一运行中的操作不会重复提交。技能与媒体站保留当前视图；技能卸载后商店恢复安装入口，旧预览、媒体引用和 Pi 安装回调不覆盖更新的草稿或反馈。前端状态保留限于当前窗口，不是应用重启恢复机制。
- 编辑草稿：笔记与自动化保存跨页面继续；笔记导航前同步读取编辑器正文，避免延迟回传丢字。助手只在手动保存时写入，旧删除或复制回调不清除、替换另一编辑会话。返回任务页恢复原自动化画布；加载远端新版本时同步更新画布，迟到读取不覆盖期间产生的编辑，包括已经保存成功的版本。
- TinyFish 授权：离开页面取消当前授权；再次进入只接受新授权的结果，不保存旧流程迟到的凭据。

### 主题

- 设置 → **主题**：独立管理显示模式、侧边栏材质、窗口背景和主题库；内置中性、暖白、冷白，以及参考 T3 Code 配色适配的石墨、樱粉、森林、海湾、余烬、鸢尾，另有纯白、北欧 Nord、日晒 Solarized，共十二套主题，均包含浅色与深色色板。纯白的浅色主背景为 `#FFFFFF`，区别于中性的奶白；Nord 使用冷灰蓝与冰蓝强调，Solarized 使用米黄 / 深青底色与青绿强调。原有九套配色保持不变。
- 背景与侧栏共用一套「效果模板」：不透明、亚克力（Windows Acrylic / macOS Menu 系统材质）、透明、半透明（底色浓度 0–100%）、模糊（半径 0–40px，背景图与侧栏背后共用一个半径）、自定义（背景 / 侧栏各一个面板）。侧栏是否跟着透由独立的「侧边栏透明」开关决定：打开就与背景同模板透出，关掉则保持实色、模板只作用在背景上；Linux 窗口不透明，只有设了背景图才有东西可透。侧栏、标题栏面板、右侧 Dock 与设置左栏共用同一套材质。
- 窗口背景支持自定义图片（最长边 1920px、JPEG 存储），可调背景不透明度、背景模糊半径，以及「默认底色不透明度」——背景图之上那层主题底色的浓度，越低图越清楚、正文对比度也越低。
- 主题卡片同时展示明暗缩略图，支持方向键选择预览。复制内置主题创建自定义主题，颜色按表面、文字与边框、强调色、危险状态分组，可用取色器或 HEX 输入编辑；编辑时显示实时预览，窄窗口自动改为单列。预览不影响当前界面；保存后点击「应用主题」切换。正在使用的自定义主题保存修改后立即更新。
- 编辑草稿在设置页之间切换时保留，保存失败可重试；删除正在使用的主题后回到中性主题。主题随本机设置及设置备份保存。
- JSON 分享：导出弹窗显示完整 JSON，可直接复制；导入弹窗粘贴 JSON 后读取、预览并保存，Escape 关闭并恢复原按钮焦点。格式为 `version: 1`，`theme` 包含 `name`、`light` 和 `dark`；每个色板必须包含全部 17 个颜色字段，值为 `#RRGGBB`。导入分配新 ID，不覆盖同名主题；不支持任意 CSS。
- 界面表面与文字使用语义主题颜色：聊天消息、审批与提问卡、运行时菜单、Markdown 图表、自动化画布、用量统计、Lens 控件、图片查看器和知识库设置均随主题切换；正在使用的自定义色板修改后同步更新。截图和图片像素、品牌图标、语法高亮及状态标识保留各自颜色，不做全局白色替换。
- 刷新首屏在应用脚本和后端设置加载前同步恢复上次已应用的明暗色板，加载背景随主题显示；跟随系统模式会重新读取当前系统明暗。首屏缓存只保存颜色，不保存供应商或凭据，后端设置读取后覆盖缓存；内容外壳挂载后恢复透明画布，保留原生材质和截图浮窗透明性。浏览器存储不可用时仍正常应用后端主题。

## 热键

都是开关，可在设置里改。

| 功能 | macOS | Windows | Linux |
|---|---|---|---|
| 打开聊天 | `⌘⇧K` | `Ctrl+Shift+K` | `Ctrl+Shift+K` |
| 快速翻译 | `⌘⌥T` | `Ctrl+Alt+T` | `Ctrl+Alt+T` |
| 截图翻译 | `⌘⇧A` | `Ctrl+Shift+A` | `Ctrl+Shift+A` |
| 选中翻译 | `⌘⇧T` | `Ctrl+Shift+T` | `Ctrl+Shift+T` |
| 替换翻译 | `⌘⇧R` | `Ctrl+Shift+R` | `Ctrl+Shift+R` |
| Lens | `⌘⇧G` | `Ctrl+Shift+G` | `Ctrl+Shift+G` |
| 标注截图 | `⌘⇧S` | `Ctrl+Shift+S` | `Ctrl+Shift+S` |
| 关闭聊天 | `⌘⇧W` | `Ctrl+Shift+W` | `Ctrl+Shift+W` |

## 下载安装

### 系统要求

- **macOS**：Apple Silicon（DMG 为 ad-hoc 签名、未公证）
- **Windows**：Windows 10 / 11（Edge WebView2，通常已自带）
- **Linux**：x86_64，主流发行版（Debian / Ubuntu / Mint、Fedora / RHEL、Arch / Manjaro 等）

从 [Releases](https://github.com/zhengyang3552/Zkivio/releases/latest) 下载，三端同一版本号：

- macOS：`Kivio.Desktop_*_aarch64.dmg`
- Windows 安装包：`Kivio.Desktop_*_x64-setup.exe`
- Windows 便携版：`Kivio.Desktop_*_x64-portable.zip`
- Debian / Ubuntu / Mint：`kivio-desktop_*_amd64.deb`
- Arch / Manjaro：`kivio-desktop-*-x86_64.pkg.tar.zst`
- AppImage：`kivio-desktop-*-x86_64.AppImage`
- NixOS：`kivio-desktop-bin-*-nix/`（closure 导出 + derivation）
- Linux 便携版：`Kivio_*_linux_x64.tar.gz`（解压即用）

macOS 首次启动：右键 → 打开，或

```bash
xattr -cr "/Applications/Kivio Desktop.app"
```

并授予「辅助功能」与「屏幕录制」权限。

**Debian / Ubuntu / Mint 用户推荐使用 apt 源**，一次配置，之后常规 `apt upgrade` 自动拿新版：

```bash
curl -fsSL https://zhengyang3552.github.io/Zkivio/key.gpg \
  | sudo gpg --dearmor -o /usr/share/keyrings/kivio-desktop.gpg
echo "deb [signed-by=/usr/share/keyrings/kivio-desktop.gpg] https://zhengyang3552.github.io/Zkivio/ ./" \
  | sudo tee /etc/apt/sources.list.d/kivio-desktop.list
sudo apt update && sudo apt install kivio-desktop
```

> 仓库已从 `kivio-linux` 更名为 `Zkivio`，Pages 地址随之变化，旧的 `.../kivio-linux/` 源已失效。之前配置过旧源的用户，重新执行上面的命令覆盖 `kivio-desktop.list` 即可，已安装的包和本地数据不受影响。

Wayland 下首次使用全局热键或截图时，会请求 xdg-desktop-portal 的相应权限。启动后按引导填供应商即可。

## 帮助

- [更新日志](https://github.com/zhengyang3552/Zkivio/releases) — 各版本下载与亮点
- [问题反馈](https://github.com/zhengyang3552/Zkivio/issues)
- QQ 群 **1104450740**

## 快速开始

1. 从 [Zkivio Releases](https://github.com/zhengyang3552/Zkivio/releases/latest) 下载安装（Debian / Ubuntu / Mint 用户推荐 apt 源，见上文），打开并完成首次引导（供应商 + 热键）。
2. **添加供应商**：设置 → 供应商 → 添加驱动 → 选预设（或自定义），填入 API Key。
3. **聊天**：`⌘⇧K` / `Ctrl+Shift+K` 打开客户端，选模型后发送。需要本机 CLI 时，在运行时选择器里切换。
4. **屏幕**：用热键翻译或打开 Lens；Wayland 下首次会请求 xdg-desktop-portal 权限。

## 常见问题

<details>
<summary><strong>需要注册账号吗？数据存在哪？</strong></summary>

不需要账号。Key 写在本机 `settings.json` 里，对话、知识库、笔记都在应用数据目录：

- macOS：`~/Library/Application Support/com.zmair.kivio`
- Windows：`%APPDATA%\com.zmair.kivio`
- Linux：`$XDG_DATA_HOME/com.zmair.kivio`（通常为 `~/.local/share/com.zmair.kivio`）

无遥测，请求只发往你配置的供应商。

</details>

<details>
<summary><strong>支持哪些外部 CLI？</strong></summary>

本机已安装即可作为对话后端：Claude Code、Codex、Cursor、OpenCode、Gemini、Kimi、Pi、Hermes、Grok、DeepSeekRuntime。可用性按本机探测；模型列表按所选 CLI 懒加载。

在 Kivio 打开的本机 CLI 聊天里，直接对 Codex 说「让 Antigravity 审查当前工作区的改动，完成后告诉我结论」。CLI 可以直接调用 Kivio-server 的 `delegate_task` 派工。需要确认目标时，先用 `orchestrator_capabilities` 查看本机可用代理和模型。子任务默认完成后通知父对话，`task_status` 可以读取文字或通过 JSON Schema 校验的结果。

查看当前会话的完整按需目录，可向 `tool_search` 传入 `{"query":"","names_only":true}`，再用具体名称查询参数。可发现的能力还包括线程与消息队列、定时与工作流、项目与 Git 工作树、附件与用户交互、GitHub Issue/PR/CI、网页预览和本机设备。目录会随会话权限及启用的服务变化。

跨设备委派时，在目标设备打开「设置 → Kivio Agent → 已连接的环境 → 管理连接」，选择一个可写对话并生成邀请。把源设备上的回环端口通过你管理的认证隧道转发到设置显示的目标回环端口。在源设备的 CLI 对话中要求连接另一台设备，再到同一设置页批准连接，填写邀请和本机转发端口。邀请五分钟内有效，请仅在连接设置的密码框中粘贴。配对后的任务继承目标对话的工作区和权限。可以逐个审阅，也可在签发邀请时预先授权一项重复任务。需要结构化结果时，将 `output_schema` 随任务提交，目标用户审阅完整结构后运行，发起方从 `task_status` 的 `output` 字段读取结果。

</details>

<details>
<summary><strong>Wayland 下热键或截图不生效？</strong></summary>

全局热键与截图经 xdg-desktop-portal 提供（GNOME / KDE 通常已带）。请确认桌面门户服务在运行、系统设置里已允许 Kivio 的相关权限；X11 会话无需门户。若更换了 Wayland 合成器，请重新触发一次权限授权。

</details>

<details>
<summary><strong>导入的 CLI 对话为什么不能换模型续聊？</strong></summary>

导入只做显示快照，历史真身仍在原 CLI。续聊走该 CLI 的原生会话，并钉在原来的工作目录。详见 [ADR-0001](docs/adr/0001-imported-cli-conversations-stay-on-their-cli.md)、[ADR-0002](docs/adr/0002-imported-history-is-a-snapshot.md)。

</details>

<details>
<summary><strong>和上游 Kivio 是什么关系？能用上游的安装包吗？</strong></summary>

Zkivio 基于上游 Kivio 代码做二次开发，应用标识与上游一致，但三端发布物都由本仓库构建，**不要与上游 Kivio 的安装包混用**。问题请提到本仓库。

</details>

## 开发

<details>
<summary><strong>环境与命令</strong></summary>

需要 Node.js 20.19+（且版本须受 ESLint 支持）、npm、Rust，以及 Tauri 2 的 Linux 依赖（webkit2gtk-4.1 等）。macOS 上 OCR sidecar 还需要 Swift。

```bash
npm install
npm run dev          # 独立 Kivio Dev：Rust + UI（macOS 会编 Swift sidecar）
npm run build:dev    # 打包独立 Kivio Dev
npm run build        # 正式版构建（保留原应用标识）
npm run dev:ui       # 只开 Vite
npm run lint
npm run typecheck
npm test
```

`Kivio Dev` 使用橙色 DEV 图标和 `com.zmair.kivio.dev` 应用标识。macOS 数据目录为
`~/Library/Application Support/com.zmair.kivio.dev`；Windows / Linux 同样按独立标识分目录。
正式版的 `com.zmair.kivio` 数据保持原位，开发版不自动复制或迁移现有配置、对话、附件、任务及备份设置。
Dev 的用户技能写入 `~/.kivio-dev/skills`，OAuth 钥匙串、Study Word 插件及本机端口也独立；首次启动全局快捷键为空，自动检查更新关闭，开发版不能安装正式版更新。
需要测试的模型请在 Dev 单独配置。项目源文件、项目技能、共享 `~/.agents/skills` 和外部 CLI 的安装及其原生会话仍是本机共享资源；不要在两个版本同时续聊同一条外部 CLI 原生会话。

直接调用 Tauri 时，开发版使用 `npx tauri dev --config src-tauri/tauri.dev.conf.json`，或
`npx tauri build --debug --bundles app --config src-tauri/tauri.dev.conf.json`（macOS 原生验证包）。
未传开发配置的 debug GUI 会在访问用户数据前拒绝启动；正式版 release 构建继续使用原身份。
`npm run test:probe` 默认连接 Dev；其他目录可显式传 `--probe-dir`。

Lint 配置位于 [`eslint.config.mjs`](eslint.config.mjs)。`@shadcn/lint` 已注册，尚未启用新规则；需要时在其中的 `rules` 对象添加所选的 `shadcn/*` 规则。参见[可用规则](https://github.com/shadcn-ui/lint#rules)和[配置示例](https://github.com/shadcn-ui/lint/blob/main/docs/design-systems.md)。

Rust 测试：

```bash
cargo test --manifest-path src-tauri/Cargo.toml
```

协议类型由 Rust 生成，改协议后需要：

```bash
npm run protocol:generate
npm run protocol:check
```

</details>

<details>
<summary><strong>架构总览</strong></summary>

```
┌─────────────────────────────────────────────────────────────┐
│                 前端（React 18 + Vite + Tailwind）            │
│   同一套 bundle，四个窗口：main / chat / lens / translate     │
└────────────────────────┬────────────────────────────────────┘
                         │ Tauri IPC · chat-protocol
┌────────────────────────▼────────────────────────────────────┐
│                  后端（Tauri 2 + Rust）                       │
│   AgentHost 循环（prepare → planning → rounds → synthesis）  │
│     ├─ GUI 聊天                                              │
│     ├─ 外部 CLI 代理                                         │
│     └─ 子代理                                                │
└─────────────────────────────────────────────────────────────┘
```

- 实时聊天走版本化 `chat-protocol`（`npm run protocol:check` 校验生成物）
- 供应商适配器：OpenAI Chat、Anthropic Messages、Gemini、OpenAI Responses（含 xAI Grok）
- 设置存在 `settings.json`（含 API Key），对话在 `conversations/`，崩溃草稿走 JSONL journal
- Linux 特有：Wayland 全局热键与截图经 xdg-desktop-portal（`src-tauri/src/linux_portal.rs`）；选中文本快捷键读 PRIMARY selection

开发约定见[统一工程规范](docs/engineering-standards.md)。

</details>

## 模型库更新

模型资料在公开仓库 [kivio-models](https://github.com/ZMGID/kivio-models) 维护。在「设置 → 关于 → 检查更新」点击「更新模型库」，即可更新模型名称、上下文、能力和参考价格，无需升级应用。更新成功后立即用于后续请求，保留用户自定义设置；启动时不自动联网更新，下载失败继续使用原库。

上游发版时自动同步最新兼容的模型库，并让 macOS 和 Windows 包携带同一个提交的快照。开发时 `npm run models:check` 校验内置数据，`npm run models:sync` 手动同步；可通过 `-- --ref <模型库提交 SHA>` 固定来源。遇到 GitHub API 限流，可设置 `GITHUB_TOKEN` 或指定提交 SHA。模型资料的修改和升版方式见模型库仓库的 README。

## 贡献

欢迎 [Issues](https://github.com/zhengyang3552/Zkivio/issues) 与 PR。提交前请确保：

- `npm run lint`
- `npm run typecheck`
- `npm test`

较大的功能请先开 issue 讨论。议题约定见 [docs/agents/issue-tracker.md](docs/agents/issue-tracker.md)。

打包、apt 源、Wayland / X11 适配相关的改动请提交到本仓库。

## Star History

[![Star History Chart](https://api.star-history.com/chart?repos=zhengyang3552/zkivio&type=date&legend=top-left)](https://www.star-history.com/?repos=zhengyang3552%2Fzkivio&type=date&legend=top-left)

## License

[GPL-3.0-or-later](LICENSE) © ZM（上游 Kivio）。本仓库的二次开发改动同样以 GPL-3.0-or-later 发布。
