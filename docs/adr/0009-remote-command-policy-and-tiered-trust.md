---
status: accepted
---

# 跨端命令策略归一与分层信任边界

2026-12-18，随着桌面多设备工作台、独立无头宿主 `kivio up` 与 `Kivio Link` 隧道投入使用，远端客户端已涵盖「局域网明文 HTTP 浏览器 Cookie 会话」「受限作用域令牌」「经 ES256 DPoP 配对的本人全权设备」与「本机管理端」四类调用方。此前 `remote_web/policy.rs` 使用多份分散白名单（`rpc_allowed`、`local_admin_rpc_allowed`、`DevelopmentCommand`）加无差别的一刀切参数拦截，导致两类问题：

1. 已通过 ES256 DPoP（含 `Kivio Link` 与 Tailscale HTTPS）完成强密钥绑定配对的本人主力设备，在管理远端宿主的**项目根目录、工具/Hooks/MCP/LSP 设置、自动化宿主节点、定时任务 Shell 预检、自托管 IM 地址**时被当作局域网弱 Cookie 一并拦截。
2. 403 拒绝仅返回泛化文本，前端无法区分「本机硬件/桌面窗口专属」「需本机管理端/CLI」「需升级为 DPoP 全权设备配对」或「路径/策略违规」，只能一刀切依赖 `isRemoteWebSession()` 隐藏控件。

本文决定用**单一命令策略清单**与**四档分层信任模型**收拢跨端权限规则，并定义前后端共享的结构化 403 与会话能力契约。

## 决定

### 1. 单一权威命令策略表与四档分层

所有宿主机命令在 `crates/kivio-remote/src/remote_web/policy.rs` 的单一声明表（`COMMAND_POLICIES`）中登记策略元数据（命令名、权限档位 `CommandTier`、读写属性、回执要求与是否远端分发），淘汰分散并存的 `rpc_allowed` / `local_admin_rpc_allowed` 平行白名单。

| 命令档位（`CommandTier`） | 含义与典型能力 | 允许的调用方（`SessionTier`） |
| :--- | :--- | :--- |
| `LocalPhysicalOnly` (`local_physical_only`) | 依赖宿主机物理桌面窗口、硬件或 OS 本地交互的能力：Lens、划词/截图翻译、窗口材质/弹窗、全局热键、`launch_at_startup`、macOS iMessage、`open/reveal` 本地文件/编辑器、OS 权限引导、桌面自更新。 | 仅本机桌面窗口内 IPC（永不经远端 RPC 分发） |
| `LocalAdminOnly` (`local_admin_only`) | 宿主机身份根与主机级管理：配对码签发、会话吊销、主令牌重置、Kivio Link 宿主配置与设备审批、本机 SSH/隧道/ClientStore、全量备份导入导出、Vault、外部 CLI 安装与宿主级 MCP 探针重载。 | `local_admin`（本机桌面端复用守护进程或宿主机 CLI） |
| `OwnerFullDevice` (`owner_full_device`) | 宿主机开发工作流与高权限环境配置：工作区文件/Git/PR/终端写操作、项目根目录创建与修改、MCP/Hooks/LSP/工作目录/审批策略设置、画布宿主节点（`action.command` / `action.file` / `action.clipboard`）、定时任务 Shell 前置预检、自托管 IM（OneBot/Mattermost/Matrix）`serverUrl` 配置。 | `local_admin`、`owner_full_device` |
| `SessionBasic` (`session_basic`) | 日常聊天读写、审批响应、Bot 与事项管理、项目/Git/文件只读浏览、笔记/知识库/媒体站与常规界面偏好设置。 | `local_admin`、`owner_full_device`、`session_basic`（及满足读写与 `requires_full_scope` 约束的 `scoped`） |

调用方会话档位（`SessionTier`）由宿主认证态唯一推导：

- `local_admin`：`LocalAdminBearer`（本机管理证明 / CLI）。
- `owner_full_device`：`Dpop` 且具备 `environment:full` 作用域并绑定非空 ES256 公钥指纹（`proof_key_thumbprint`）。
- `session_basic`：同源 `HttpOnly; SameSite=Strict` 局域网浏览器 Cookie 会话。
- `scoped`：受限作用域（`access:read`、`access:write`）或未绑定 DPoP 公钥指纹的受限令牌。

### 2. 分层信任边界：弱 Cookie 基础会话 vs 全权设备 DPoP 会话

- **弱 Cookie（`session_basic`）与受限会话（`scoped`）**：运行在明文局域网 HTTP 或受限授权下，继续执行原有严格参数守卫——禁止修改项目根目录、改动安全敏感设置（`hooks` / `mcp` / `lsp` / `workingDirectory` / `approvalPolicy`）、编写或测试宿主命令/文件/剪贴板自动化节点、修改定时任务 Shell 预检及改动自托管 IM `serverUrl`，拒绝时返回 `requires_full_device`。
- **全权设备（`owner_full_device`）**：经由安全上下文（HTTPS / Tailscale HTTPS / `Kivio Link`）完成 ES256 密钥绑定，每笔请求现签 DPoP Proof 且持有 `environment:full` 作用域。在跨档红线内开放上述 5 类宿主机开发与配置能力，使手机/平板/副机桌面端能够完整管理主力机与远程 VPS 宿主。

### 3. 前后端结构化协议契约

1. **结构化 403 JSON 信封**（`/api/v1/rpc`）：
   - 携带 `ok: false`、`error`（兼容旧客户端可读字符串）、`message`、`code`（`local_only` | `local_admin_only` | `requires_full_device` | `policy_denied`）以及可选 `requiredTier`（`local_physical_only` | `local_admin_only` | `owner_full_device`，`policy_denied` 省略）。
   - 非 403 错误（如 400 版本冲突、401 吊销、409 回执冲突）与旧版无 `code` 403 响应保持 100% 向后兼容。
   - 前端在 `src/api/environmentContracts.ts` 维护唯一解析与格式化入口（`parseRemotePolicyError` / `formatRemotePolicyError` / `RemoteHttpError`），由 `src/api/remoteBridge.ts` 与 `src/environment-runtime/session.ts` 共同复用，为 4 类错误提供明确可操作的提示（尤其是 `requires_full_device` 引导用户改用 HTTPS/Tailscale HTTPS ES256 DPoP 或 Kivio Link 完成全权设备配对）。
2. **WebSocket `hello` 帧增量字段 `sessionTier` 与前端能力分离**：
   - 宿主在 WS `hello` 帧附加 `sessionTier`；连接旧版宿主省略该字段时，前端按认证方式安全回退（`LocalDaemon` → `local_admin`、`Dpop` → `owner_full_device`、`SameOriginCookie` → `session_basic`、`Bearer` → `scoped`）。
   - 前端将 **`hostPhysicalTools`**（当前查看的环境是否为本机物理桌面窗口）与 **`sessionTier`**（当前会话权限档位）解耦：本机物理专属入口（启动与窗口、热键、屏幕翻译、Lens、电脑操控、macOS 权限与 iMessage）依据 `hostPhysicalTools` 隐藏，而宿主机配置入口依据 `sessionTier` 给出清晰能力提示并交由宿主后端最终鉴权。

## 约束（不可突破的安全红线）

1. **`LocalPhysicalOnly` 零远端暴露。** 物理桌面与硬件能力永不标记为 `rpc_dispatched`；在 `save_settings` 与 IM 参数守卫中，`launch_at_startup`、`hotkey_bindings` 与 `imessage` / `imessageDbPath` 对所有非 `local_admin` 会话（含 `owner_full_device`）一律返回 `local_only`。
2. **`app_data_dir()` 隔离对所有远端档位生效。** 即便 `owner_full_device` 允许设置项目 `rootPath` 与 `native_tools.working_directory`，宿主机仍强制校验目标路径必须是规范绝对路径、无 `..` 越界、且既不位于 `app_data_dir()` 内部也不包裹 `app_data_dir()`，违规返回 `policy_denied`。
3. **静态资产与凭据红线不变。** `/api/v1/asset` 与签名资产路由继续以白名单 + `private_asset` 双重防御隔离 `external-cli-providers/`、凭据、配置与 SQLite；所有本机凭据继续以 `0700`/`0600` 原子 JSON 落盘于 `app_data_dir()`，**严禁使用系统钥匙串（Keychain / Credential Manager / Secret Service / `keyring`）**。
4. **受限作用域与弱 Cookie 天花板不抬升。** `access:read` 禁止一切写操作；`access:write` 禁止 `requires_full_scope` 与 `owner_full_device` 操作；明文局域网 Cookie 永不获得宿主 Shell、文件系统写权限或安全设置修改权。
5. **后端为唯一授权权威。** 前端的 `hostPhysicalTools`、`sessionTier` 与只读命令判定仅用于交互引导与避免无效请求，绝不替代宿主机对每次 RPC 与参数的权威校验。

## 取舍

- 接受前端沿用同一套设置/工作台页面并通过 `hostPhysicalTools` + `sessionTier` + 结构化 403 引导处理差异，而不为局域网 Cookie 与 DPoP 全权设备维护两套重复界面。
- 接受远端 `owner_full_device` 通过路径输入而非本机原生目录选择器填写宿主机路径，依赖宿主机路径校验与 `app_data_dir()` 围栏保证安全。
- 不将 `LocalAdminOnly`（配对码签发、会话吊销、主令牌重置、全量备份、Vault）下放给远端 `owner_full_device`：信任根与凭据箱的变更必须要求对宿主机本机桌面端或 CLI 的直接控制。

## 验收

- 策略表唯一性与不变量测试：`COMMAND_POLICIES` 无重复项，所有 `LocalPhysicalOnly` 条目 `rpc_dispatched == false`。
- 后端鉴权与参数守卫单测：覆盖 `local_admin`、`owner_full_device`、`session_basic`（Cookie）与 `scoped` 在 5 类松绑能力及全部红线边界上的放行与结构化 403 输出。
- 前端协议与界面单测：覆盖 4 类结构化 403 解析/格式化、旧版无 `code` 403 兼容、WS `hello.sessionTier` 透传与安全回退、只读命令契约与 `SettingsShell` / `ImChannelModal` / `KivioLinkEnvironmentsSection` 能力提示。
