# 网站与 Kivio Link 部署说明

本目录（`website/`）是 Kivio 官网静态站（`https://kivio-desktop.xyz`），与 `Kivio Link` 零信任协同网关（`https://link.kivio-desktop.xyz`）共机部署在原生 Caddy 之下。

> 安全约定：版本库中**不写入任何真实服务器公网 IP 或私钥路径**；部署时通过本机环境变量或 `~/.ssh/config` 指定连接参数。

## 架构与站点拓扑

服务器运行原生 **Caddy**（systemd 服务 `caddy.service`），自动签发并续期 Let's Encrypt TLS 证书：

- **`kivio-desktop.xyz`**：Caddy 静态站点，根目录为 `/var/www/kivio-desktop`（`file_server` + `encode zstd gzip`）。
- **`www.kivio-desktop.xyz`**：`301` / `308` 永久重定向至 `https://kivio-desktop.xyz{uri}`。
- **`link.kivio-desktop.xyz`**：Caddy 反向代理至本机 `kivio-link.service`（`127.0.0.1:<kivio-link-port>`），仅对外承载 Kivio 客户端与 CLI 的零信任协同协议与 OAuth 授权流程（`/api/v1/*`、`/oauth/*`、`/device`、`/t/*`）；根路径与内部运维管理后台（`/admin`、`/api/v1/admin/*`）严格禁止对外网暴露，仅允许运维人员通过本机 SSH 端口转发访问 `127.0.0.1:<kivio-link-port>/admin`。

Caddy 配置路径：`/etc/caddy/Caddyfile`。

## 公开插件市场

官网的 [插件市场索引](https://kivio-desktop.xyz/plugin-market/v1/index.json) 和按 SHA-256 寻址的压缩包由 Caddy 的独立路由提供。保留主站中的 `import /opt/kivio-plugin-market/routes-*.caddy` 对应的具体文件引用。镜像数据放在 `/var/lib/kivio-plugin-market/v1`，与下文会清空的官网静态目录分开。

`kivio-plugin-market.timer` 每五分钟检查已签名的发布分支。更新插件无需重新部署官网。服务器初始化、验签、回滚和检查步骤见[插件市场维护手册](../ops/plugin-market/README.md)。

[`/plugins/`](https://kivio-desktop.xyz/plugins/) 由 `website/plugins/` 直接提供，读取同源的 `/plugin-market/v1/catalog.json` 和图标。首次部署时先部署镜像服务。英文文案按插件 ID 和版本匹配 `plugins/en.js`，新版本缺少翻译时使用目录原文。详情页可通过 `/plugins/?plugin=github` 分享。桌面协议由正式安装包注册，网站不会发送安装指令。

本地页面回归可在仓库根目录运行 `npm run test:browser -- website-market.spec.mjs`，测试使用独立目录样本。

## 域名解析

- `@`（`kivio-desktop.xyz`）A 记录 → `<server-ip>`
- `www`（`www.kivio-desktop.xyz`）A 记录 → `<server-ip>`
- `link`（`link.kivio-desktop.xyz`）A 记录 → `<server-ip>`

## 同步生成文档

官网文档中的「插件与格式」和「工作流 Hooks」两篇由仓库规范自动生成：

- `docs/agents/kivio-plugin-format.md`
- `docs/agents/plugin-hooks.md`
- `docs/schemas/kivio-plugin.v1.schema.json`

发布前先在仓库根目录同步生成产物（不要直接手改那两篇生成段落）：

```bash
node scripts/sync-plugin-docs.mjs
```

## 部署官网静态站

发布脚本打包前运行 `node scripts/version-website-assets.mjs`，按 CSS、入口脚本和网站图标的 SHA-256 更新 HTML 引用。单独发布某个资源时也要运行此命令，并同步对应的 HTML 页面。为避免重复使用旧页面，在主站的 Caddy 配置内保留以下规则，允许命中 ETag 后返回 304。插件归档和图标仍按内容摘要长期缓存。

```caddyfile
@sitePages path / /plugins /plugins/ /docs /docs/ *.html *.css *.js
header @sitePages Cache-Control "no-cache, must-revalidate"
```

`website/deploy.sh` 会打包 `website/`（自动排除 `deploy.sh`、`DEPLOY.md`、`STYLE.md`）并通过 SSH 解压到 `/var/www/kivio-desktop`，即时生效，Caddy 无需重启：

```bash
KIVIO_DEPLOY_HOST=root@<server-ip> \
KIVIO_DEPLOY_PORT=<ssh-port> \
KIVIO_DEPLOY_KEY=/path/to/ssh_private_key \
./website/deploy.sh
```

支持的可选环境变量：

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `KIVIO_DEPLOY_HOST` | `root@kivio-desktop.xyz` | SSH 目标主机（如 `root@<server-ip>`） |
| `KIVIO_DEPLOY_PORT` | `22` | SSH 端口 |
| `KIVIO_DEPLOY_KEY` | 空（走默认 SSH Agent / 配置） | 指定私钥文件路径（自动附加 `-o IdentitiesOnly=yes`） |
| `KIVIO_DEPLOY_DEST` | `/var/www/kivio-desktop` | 服务器上的 Caddy 静态站点根目录 |

> 注意：`deploy.sh` 在解压前会先清理目标目录（`find "$DEST" -mindepth 1 -delete`），确保已退役的旧静态资源不会残留在服务器上，并自动设置 `a+rX` 读取权限供 Caddy 直接提供服务。
