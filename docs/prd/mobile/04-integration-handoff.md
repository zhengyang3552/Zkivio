# Kivio Mobile 接入主仓的开发任务

你负责 `kivio-mobile` 仓库。请直接完成以下改造、联调、升级安装和验收，交付可安装的 Android APK。同步维护 iOS 的协议和业务行为，签名或设备不足时注明验证范围，继续完成 Android。手机只远程控制电脑上的 Agent 和 Bot。保留现有工作区和未提交改动，不发布、不推送、不部署服务器，不修改桌面仓库。

## 1. 切换联调基线

桌面、独立 Host 和 Link 的实现现已放入相邻的 `../Kivio` 工作区。本轮请使用该工作区实际构建的产物。旧版 `cb228810` 加 `host/*.patch` 缺少本轮改进，禁止再次套用。先读手机端的 PRD、验收记录和运行脚本，再对照以下位置。

- Host 能力位见 `src-tauri/src/kivio_link/environment.rs`，授权和续期见同目录 `auth.rs`。RPC 见 `src-tauri/src/remote_web/backend.rs` 和 `server/receipts.rs`。
- 手机通知见 `src-tauri/src/remote_web/push.rs`、`push/delivery.rs` 和 `crates/kivio-link-server/src/routes/mobile_push.rs`。
- 更新手机仓库的 `scripts/host.sh`、`link.sh`、`protocol.mjs`、`modules/kivio-transport/tests/delivery.sh` 和相关说明。允许显式传入主仓目录或已构建二进制。清理重复补丁依赖，生产构建不能套用测试代理、测试根证书或模拟推送。主仓集成提交存在后再固定对应 SHA，别把当前旧 HEAD 标成已集成。独立克隆手机仓库仍能安装依赖、测试和构建 APK。

## 2. 同一台电脑只出现一次

这是最高优先级。已在新版独立 Host 上用两个独立 DPoP 会话模拟两条线路，走 createMobile、makeDirectorySnapshot、rows 和 feed。一个环境原有的 1 个项目、1 个 Bot 和 1 个普通对话都显示成 2 个。这个复现覆盖手机共享状态和列表投影，仍需在原生端用真实 Link 加直连复验。先写回归测试，再修改原生账号、连接管理和共享状态。重点检查 Android 的 `Accounts.kt`、`KivioTransportModule.kt`、iOS 对应实现，以及 `src/core/mobile.ts`、`src/ui/catalog.ts` 和 `feed.ts`。

1. 让同一 Host 分别通过 Link 和 HTTPS 直连进入目录。验证环境身份和宿主密钥后，以环境为设备，以环境、资源类型和本地 ID 为资源标识。名称和 URL 仅供展示和连接。身份不一致时阻止合并并提示重新核验。
2. 设备、项目、Bot、会话、任务、待处理、通知和未读数均去重。两台不同电脑即使项目同名、各项 ID 相同，也各自保留。默认展示所有设备，设备详情中可看线路，不增加全局切换。界面默认浅色，手机本地偏好独立保存。
3. 每条连接保留自己的授权、能力位、游标和连接代次。拒绝旧连接迟到的快照覆盖新数据。切换线路时重新核对访问范围，禁止合并权限或向受限会话展示另一授权的私有缓存。登出 Link、忘记直连和撤销设备分别清理对应数据，保留未撤销路径的草稿。
4. 写入固定原环境、原资源、授权主体和 commandId。Host 回执按环境和 DPoP 公钥指纹等主体隔离。响应丢失时从原主体查 `kivio_command_status`，等待核对期间显示待确认。切勿换密钥、换设备或生成新编号补发。原主体恢复后核对并收敛。终端输入、正在上传的附件、审批和停止都不得自动移交另一授权。

## 3. 连接、恢复和控制

- 首选同一 Kivio Link 账号发现电脑，兼容原有登录方式和设备授权。直连仅接收可信 HTTPS 地址及其 `/#pair=...` 一次性码，保留反向代理子路径。遇到 HTTP 码时解释它供浏览器使用，并提供返回 Link 或输入 HTTPS 的入口。不要自动改协议、关闭证书校验或引导用户公开 HTTP。
- 直连访问令牌为 1 小时，最新凭据在未撤销时可用原 DPoP 密钥签名续期，滚动窗口为 30 天。休眠恢复时串行续期并原子替换凭据，再重连 WS 和补读。Link 环境会话按原流程重新获取。区分离线、授权已撤销和需要重新登录，临时断网不清草稿。
- 按 Host 实际能力启用功能。缺能力时清楚提示升级，尤其不能退回无轮次校验的停止或确认。以下四个写命令都要稳定的 commandId 和完整授权。

| Host 能力 | 客户端行为 |
|---|---|
| conditionalChatStop / conditionalChatConsent | chat_stop_run、chat_consent_run 携带 conversationId 和 expectedRunId。确认另带 granted。旧轮次冲突时刷新，保留当前轮次。处理停止返回的 warning。|
| conditionalAutomationCancel | automation_cancel_run 携带 id 与 expectedRunId。取消后同秒再次启动，活动状态和历史以新运行记录为准。|
| botGroups | bot_groups 读取，bot_group_post 同宿主 1 至 8 名接收 Bot。固定 input.postId，后续沿用原组 id。回执仅凭 id、postId、botId、conversationId 核对。跨机仍用已授权的单任务转交。|
| mobileCatalog | mobile_catalog 获取可用模型、提供商标识和宿主时区。收件箱按 environmentId 和原会话、消息、运行、交互 ID 定位，打开前重新确认状态。|
| dock_capabilities.filePages 和 projectPreview | 按独立能力开放文件分页和预览。dock_fs_page 使用返回的 next 字节位置，检查 modified 和 size，文件变动从头读，binary 时停止。保留工作区、终端及预览的原有授权隔离。|

## 4. 锁屏提醒独立于控制权限

重点修改 Android 的 `PushRelay.kt`、`UnifiedPush.kt` 和 iOS 的 `Push.swift`。只对用户已开启、宿主允许、服务可用的 Link 原生推送启用长租约。直连和浏览器原有路径保持兼容。

1. 查询 Host 的 `nativePushRelay === 1` 和 `mobilePushLeaseSeconds`。向 Link 的 `POST /api/v1/environments/{environmentId}/mobile-push` 发送带账号授权与设备 DPoP 的 status。沿用 channel、route 及 APNs 的 bundleId、environment。确认 available、maxLeaseSeconds。
2. 两端均声明支持时，取不超过两端上限及 86400 秒的正整数。Link register 的参数叫 `lease`，单位秒。读取返回的 route 与 `leaseUntil`，后者是 Unix 毫秒。同一目标续租可返回原 route，不能因此跳过 Host 续租。
3. Host 的 `device_push_subscribe` 在 args 顶层加 `nativeUnifiedPush: true`、`linkManaged: true`、`leaseSeconds`。保留 zh、completed、subscription.keys。subscription.endpoint 用不透明 route，subscription.expirationTime 用不晚于 Link 截止时间的毫秒值。通过带 endpoint 的 `device_push_key` 查询 registered、leaseUntil，取 Host 与 Link 较早的截止时间。两端成功后才显示已启用。Android 当前使用毫秒，Swift 的 now() 使用秒，转换一次后再比较。
4. 新模式下，接收和展示有效期独立于控制令牌。清除原来硬编码的一小时和 grant.expires 截断，包含前台续租、后台接收和状态显示。控制令牌失效时只允许通用提醒。点开后重新鉴权并按原环境补读，禁止直接执行。旧端缺字段走原短时策略，未配置服务、无分发器或用户拒绝时保留前台收件箱。
5. 退出账号、禁用提醒或解除绑定时，尽量完成 Host unsubscribe 和 Link remove，立即移除本机映射。离线不能确认时标记状态，过期不得继续收取。路由轮换、重复投递、锁屏超过一小时、越过租期、解绑后重连都要测。不得将任何凭据、推送端点或验证码写入日志、SQLite、前端快照或系统钥匙串，按项目私有文件规范保存。

## 5. 交付验收

在桌面仓库执行 `npm run build:host` 和 `cargo build --locked --manifest-path crates/kivio-link-server/Cargo.toml`。使用 Cargo metadata 返回的 target_directory 定位本地二进制。手机仓库执行现有类型检查、单测、原生传输和以下隔离测试，替换变量为实际路径。

```sh
KIVIO_LAB_PREVIEW=1 ./node_modules/.bin/tsx scripts/core-lab.ts "$HOST"
KIVIO_LINK_PUSH_LAB=1 bash modules/kivio-transport/tests/run.sh "$HOST" "$LINK"
```

- 增加同机双线路与异机同 ID 两套场景。覆盖离线冷启动、延迟回包、未知回执、授权变化、停止旧运行、群发重试、锁屏与通知跳转。用隔离数据、模拟模型及本地分发器，不触碰用户真实项目。
- 核对 `app.config.js`、`scripts/apk.sh`、`scripts/ios.sh` 和 CI，统一构建号。已有 1.0.5 (12)，下一版取高于所有已交付包的编号，至少 13。用原签名验证覆盖安装、草稿和授权迁移，禁止靠卸载绕过。交付 APK 路径、版本、SHA-256、验签结果和关键界面截图。
- 汇报哪些在真机、模拟器、JVM、Swift 测试进程或模拟服务验证过。区分注册成功、服务接收和真实手机展示。列出未实测项和确切阻塞。完成所有可独立推进的项再汇报。
