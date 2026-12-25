# Kivio 插件市场发布与恢复

[公开仓库](https://github.com/kivio-app/kivio-plugins)的 `main` 存放可投稿的插件源码和贡献规则，`registry` 存放已签名快照。GitHub Actions 的 [Registry](https://github.com/kivio-app/kivio-plugins/actions/workflows/registry.yml) 每次生成待审产物，PR 和主分支构建均不接触签名凭据。官网只读同步已经批准的目录，和 Link 账号系统相互独立。所有命令从 Kivio 根目录执行。

## 发布机审核

使用 GitHub CLI、Git、Python 3.11+ 与 OpenSSL 3。审批人保存私钥，官网、Actions 和客户端只需要公钥。不要在投稿者提供的环境内签名。首次在发布机上克隆一次分发分支，之后每次发版前同步到最新。保持快照仓库干净。

```sh
D="$HOME/KivioPluginDistribution"
K="$HOME/Library/Application Support/com.zmair.kivio.market-publisher"
git clone --branch registry --single-branch https://github.com/kivio-app/kivio-plugins.git "$D"
git -C "$D" pull --ff-only
git -C "$D" status --short
gh run list -R kivio-app/kivio-plugins -w registry.yml --branch main --limit 5
```

选定成功的 run ID，使用空的审核输出目录。以下环境变量中的 `RUN` 来自上一步，`SHA` 和 `DIGEST` 来自重建结果。首次建市没有历史索引时，才用 `--initial` 代替 `--directory "$D/v1"`。

```sh
C="$(mktemp -d)/candidate"
python3 ops/plugin-market/review.py "$RUN" "$C" --directory "$D/v1"
```

`review.py` 限制仓库、分支、工作流、事件和当前提交，按本地固定的构建器 SHA-256 重建，逐字节比较整包与单包。构建器变更需独立审查后更新指纹。若 CI 产物过期，在 main 重新手动运行 Registry。审批人检查输出的完整源码差异和 `report.json`，尤其是新插件、来源变更、Skills 指令、脚本、OAuth、网络目标、二进制依赖、Hooks 及 MCP 权限。此报告以上次正式签名目录为基线。`ci-review.json` 用于辅助核对本次推送。拒绝时保持 registry 不动，回到源码仓修复。

批准后签名，先用实际宿主验证加载和导入，再推送完整快照。不要强推旧目录。

```sh
python3 ops/plugin-market/publish.py --directory "$D/v1" --key-dir "$K" \
  --archive "$C/catalog.zip" --commit "$SHA" --digest "$DIGEST"
KIVIO_MARKET_TEST_DIR="$D/v1" cargo test --locked --manifest-path src-tauri/Cargo.toml --lib \
  market::registry::tests::verify_production_release -- --ignored --nocapture
git -C "$D" add v1/index.json v1/history v1/archives
git -C "$D" commit -m "Publish reviewed plugin snapshot $SHA"
git -C "$D" push origin registry
```

回滚时用下列命令替代签名步骤，重复验证与推送。历史包和签名仍可核验，回滚生成更大的发布序号。客户端不会静默降级已经安装的新版本。若问题涉及已安装插件，应停用受影响的插件并发布更高的修复版本。

```sh
python3 ops/plugin-market/publish.py --directory "$D/v1" --key-dir "$K" --rollback "$PREVIOUS_SEQUENCE"
```

保存 `signing.json` 的加密离线备份。密钥目录权限 0700，文件 0600。不要上传到服务器或仓库。丢失私钥后需换钥、升级客户端信任根并同步调整镜像公钥。仅首次建立新信任根时可在独立目录用 `signing.py --create`。

## 官网部署与验收

服务器依赖 Caddy、systemd、Python 3.9+ 与 python3-cryptography。按照 [官网部署约定](../../website/DEPLOY.md) 使用原有 SSH 身份。只上传以下五个文件，安装器先验证新站点配置再重载，保留 Caddyfile 备份。

```sh
cd ops/plugin-market
COPYFILE_DISABLE=1 tar -czf - mirror.py install.sh routes.caddy kivio-plugin-market.service kivio-plugin-market.timer |
  ssh "$DEPLOY_TARGET" 'set -eu; d=$(mktemp -d); cd "$d"; tar xzf -; sh install.sh'
```

镜像服务使用无登录权限的独立用户，目录位于 `/var/lib/kivio-plugin-market/v1`。五分钟检查一次 GitHub 签名索引。先下载并校验归档，最后原子替换索引。旧签名、同序号冲突、签名无效、传输失败或损坏会保留上次可用版本。手动同步和查看故障用 `systemctl start kivio-plugin-market.service` 与 `journalctl -u kivio-plugin-market.service`。官网部署时不清理该目录。客户端访问主站失败时可从同一 GitHub 分支获取已签名内容。

### 网页市场同步

[网页市场](https://kivio-desktop.xyz/plugins/)与桌面市场共用上面的签名归档。镜像先生成图标和版本记录，再依次原子替换桌面索引和[网页目录](https://kivio-desktop.xyz/plugin-market/v1/catalog.json)。网页只读目录。客户端仍独立核验签名和归档，不从网页读取安装地址或执行命令。部署网页无需复制插件包，插件更新也无需重新部署网页。

- 目录的 `sequence`、`publishedAt` 和 `commit` 来自当前发布。每个插件的 `history` 按发布序号倒排，首次上架、版本变化、重新上架和回滚到不同版本均保留记录。其他插件更新不会改变该插件的发布时间。未签名的旧源码版本不计入记录。
- 对外仅开放 `index.json`、`catalog.json`、`archives/<sha256>.zip` 与 `icons/<sha256>.png` 或 `.svg`。图标限 512 KiB，PNG 每边不超过 2048 像素。SVG 仅保留静态图形和内部引用。脚本、外部资源或不支持的标记会令审核预检失败，应先修复图标或改用 PNG。
- 从上一版升级时重跑安装器即可。即使签名序号没有变化，镜像也会补建网页目录、修复损坏的图标。缺失的历史按序核验各次签名和归档，再从中重建本地 `timeline`。恢复期间请保留服务器的 `history/`、`archives/` 和 GitHub 的发布历史。若历史回填中断，下一次同步复用曾经获取且核验通过的文件。

### 验收

回到 Kivio 根目录运行以下命令。部署后确认 `catalog.json` 的 `sequence` 和本次发布一致，图标响应包含 CSP 和 `nosniff`。

```sh
python3 -m unittest discover -s ops/plugin-market
curl -fsS https://kivio-desktop.xyz/plugin-market/v1/index.json | cmp - "$D/v1/index.json"
curl -fsS https://kivio-desktop.xyz/plugin-market/v1/catalog.json | python3 -c 'import json,sys; d=json.load(sys.stdin); print(d["sequence"], len(d["plugins"]), d["commit"])'
icon=$(curl -fsS https://kivio-desktop.xyz/plugin-market/v1/catalog.json | python3 -c 'import json,sys; print(json.load(sys.stdin)["plugins"][0]["icon"])')
curl -fsSI "https://kivio-desktop.xyz$icon"
node scripts/test-standalone-host.mjs src-tauri/target/host/kivio --market-online
```

最后一条需要新构建的宿主，会创建临时数据目录和两个本机进程，验证真实市场、安装设备、停用、重放和卸载。不会向日常使用的宿主安装测试插件。
