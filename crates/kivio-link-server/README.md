# Kivio Link 移动端接入

Link 负责账号、设备发现和隧道。对话、Bot、任务执行、命令回执和通知收件箱都归原宿主。手机通过同账号登录，对每台电脑分别取得授权，也可以使用受信任的 HTTPS 代理直连。详见[客户端交接和联调](../../docs/prd/mobile/04-integration-handoff.md)。

## 本地验证

从主仓根目录执行以下命令。将构建好的服务端与当前 Host 一起验收，不需要额外手机补丁。

```sh
cargo test --locked --manifest-path crates/kivio-link-server/Cargo.toml
cargo build --locked --manifest-path crates/kivio-link-server/Cargo.toml
npm run build:host
```

服务端绑定私有接口，例如 `KIVIO_LINK_BIND=127.0.0.1:8795`。配置 `KIVIO_LINK_PUBLIC_URL` 为真实外部 HTTPS 地址，含子路径。反向代理必须转发 WebSocket，保留外部 Host、协议和请求路径。继续使用已有 `KIVIO_LINK_DB_PATH` 和 `KIVIO_LINK_SIGNING_KEY_PATH`。替换服务前备份私有数据，使用同一份凭据和数据库的实例保持单进程。禁止在代理或服务日志中记录认证头、票据、推送端点和请求正文。

## 可选的锁屏提醒

默认不开通供应商。未配置、授权不足或手机拒绝通知时，可在前台从原宿主补读。启用时还需要 Host 开启完成通知、Link 允许该环境发送通知、手机主动订阅并持有完整环境权限。

| 通道 | 服务端配置 |
|---|---|
| Android UnifiedPush | `KIVIO_LINK_UNIFIEDPUSH_PREFIX` 指向管理员认可的分发器 HTTPS 前缀，以斜线结尾。例如 `https://push.example.invalid/notify/`。手机端使用支持 VAPID 的对应分发器。Host 独立分发使用另一项 `KIVIO_UNIFIEDPUSH_PREFIX`。 |
| Apple APNs | 设 `KIVIO_LINK_APNS=1`。在签名文件同目录私下原子写入 `mobile-apns.json`，仅含 teamId、keyId、bundleId、environment、privateKeyPem。environment 取 development 或 production，须和应用签名一致。私钥使用 Apple 提供的 PKCS#8 PEM。 |

路由和 VAPID 签名材料保存在签名文件同目录的 `mobile-push.json`。目录和文件在 Unix 上分别为 0700 和 0600。禁止上传到仓库、业务数据库或通用同步服务。

手机通过 `POST /api/v1/environments/{environmentId}/mobile-push` 管理本机注册，使用账号授权与 DPoP。Host 用环境凭据和短期签名向 `POST /api/v1/mobile-push/publish` 投递。两端均支持、用户已启用且手机显式申请时，提醒授权最多持续 24 小时。操作授权仍按原会话到期。注销时手机应先删除两端订阅，关闭环境通知或解绑将禁止 Link 后续投递。已经交给系统分发器的提醒无法撤回。

## 上线核对

先部署兼容旧客户端的 Link，再更新 Host 和桌面，最后启用新版手机端。服务未配置时，确认 status 返回 available=false。配置后用隔离设备核验注册、断网重连、重复通知、锁屏、取消订阅和解除绑定。仅收到服务端成功响应不能证明手机已展示通知。回滚之前先关闭推送，保留原密钥及数据库，恢复已验证的旧程序。
