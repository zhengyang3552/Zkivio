# Release Packaging

This document is the required release checklist for Kivio Desktop installers. Do not publish a new release only from memory; follow this file.

## Current Packaging Flow

Kivio Desktop is packaged by Tauri.

Local packaging (debug / inspect only — published installers come from GitHub Actions):

```bash
npm ci
npm run lint
npm run typecheck
cargo test --manifest-path src-tauri/Cargo.toml
npm run build
```

`npm run build` runs:

1. `npm run package:check`
   - Verifies app/lockfile versions, MSI version inheritance, and resource mappings.
2. `npm run icons:check`
   - Verifies Windows assets against their unpadded source without changing macOS icons.
3. `npm run build:swift`
   - Builds the macOS Swift sidecars.
   - On non-macOS platforms, creates stub binaries so Tauri `externalBin` validation passes.
4. `npm run protocol:check`
   - Verifies committed chat protocol artifacts.
5. `tauri build`
   - Runs `beforeBuildCommand` from `src-tauri/tauri.conf.json`, currently `npm run build:ui`.
   - Vite writes the production frontend to `dist/`.
   - Tauri packages `dist/`, configured `externalBin` files, configured `resources`, and platform icons into DMG / MSI / NSIS bundles.

GitHub release packaging (this is the official path — do not build installers locally):

Zkivio 的 CI 只保留四个工作流,打包与发布彻底分开:

| 工作流 | 触发 | 作用 |
|---|---|---|
| `.github/workflows/package-windows.yml` | push `main` / 手动 | Windows x64 NSIS 安装包 |
| `.github/workflows/package-macos.yml` | push `main` / 手动 | macOS(Apple Silicon)DMG |
| `.github/workflows/package-linux.yml` | push `main` / 手动 | Linux x64:tar.gz / deb / Arch / AppImage / 源码包 / Nix |
| `.github/workflows/release.yml` | Release created / published / 手动 | 把最近成功的包挂到 Release,并更新 apt 源 |

前三个只做「编译 + 打包 + 上传 artifact」,不跑 lint / typecheck / 单测,也不碰 Release;
产物在 Actions artifact 里保留 30 天。第四个不重新编译,只搬运已经下载测过的包。

### 防止「改了没生效」:包里的前端必须是当前源码构建的

前端资源由 `tauri::generate_context!()` 在编译期用 `include_bytes!` 嵌进二进制。本仓库的
`tauri-build` 没开 `codegen` 特性,所以 `dist/` 默认只能靠 cargo 的 mtime 判定刷新:
缓存归还的 `target/`、解压安装包带出的旧 `dist`、时钟倒挂都会让 cargo 认为 app crate 仍是
Fresh,于是一份旧前端被原样焊进安装包。三道防护:

1. `src-tauri/build.rs` 显式 `cargo:rerun-if-changed=../dist`;
2. 三个打包工作流在编译前 `rm -rf dist` + `cargo clean -p kivio`,逼 app crate 重编;
3. 编译后 `npm run check:frontend-build` 反证:`dist/index.html` 引用的产物必须齐全,
   且 `dist/` 不能比 `src/`、`public/`、`index.html`、`vite.config.ts`、`package.json` 旧。

每个产物集里还会带一份 `BUILD-INFO-<platform>.txt`(commit / ref / run-id / version /
dist 文件数 / 生成时间)。拿到旧包时先看它,就能确认这个包到底含哪个提交。

Release steps:

1. Bump versions in `package.json`, `package-lock.json`, `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock`, and `src-tauri/tauri.conf.json`.
2. Write the bilingual GitHub body under `docs/releases/vX.Y.Z.md`. On the READMEs, **only** bump the version pointer in 功能 / Features (see [README format](#readme-format)). Do not restyle or replace `README.md` / `README.en.md`.
3. Commit and push `main`, then wait for the three packaging runs of that commit:
   ```bash
   gh run list --repo zhengyang3552/Zkivio --branch main --limit 5
   ```
4. 在网页上创建 Release(tag `vX.Y.Z`,说明写双语正文)。`release.yml` 监听 `release: created`:
   优先取 tag 指向提交自身的成功打包运行(没有就回退到 `main` 上最近一次成功运行),核对产物
   版本等于该提交 `src-tauri/tauri.conf.json` 的版本,然后把三个平台的 artifact 原样挂上去。
   版本对不上会直接失败——等打包跑完再发布即可。漏挂或失败时手动补跑:
   ```bash
   gh workflow run release.yml --repo zhengyang3552/Zkivio --ref main -f tag=vX.Y.Z
   ```
5. 正式发布(`published`)后同一个工作流再更新 apt 源:deb 入库 `pool/`、重建
   `Packages` / `Packages.gz` / `Release` / `InRelease` 并提交回 `main`,用户 `apt upgrade`
   即可升级;draft Release 会跳过这一步(资产匿名不可下载)。
6. Verify the release assets:
   ```bash
   gh release view vX.Y.Z --repo zhengyang3552/Zkivio --json url,assets
   ```
   - DMG 是 **ad-hoc signed and unnotarized**:首次启动需右键 → 打开,或
     `xattr -cr "/Applications/Kivio Desktop.app"`。Windows 安装包暂无发布者签名。
   - 产物文件名里的空格会被 GitHub 换成点(`Kivio.Desktop_X.Y.Z_x64-setup.exe`)。
   - Release 说明由你在网页里写,工作流只挂资产,不覆盖说明。

## Major Release Spotlight Modal

Kivio supports an optional, curated two-column spotlight modal (`src/chat/releaseHighlights/ReleaseHighlightsModal.tsx`) shown **once** on first launch after an existing user upgrades to a matching version:

- **Authoring entry point:** `src/chat/releaseHighlights/catalog.ts` (`RELEASE_HIGHLIGHTS`).
- **Not every version has one:** Only add an entry when the user explicitly confirms that the upcoming release ships a flagship feature or major update worth highlighting.
- **Version matching & persistence:**
  - `id`: globally unique string (e.g. `'release-4.1-bots'`), recorded into `settings.seenReleaseHighlights` once closed or acted upon so it never repeats.
  - `version`: exact version (`'4.1.0'`) or series prefix (`'4.1.'` / `'4.1.x'` so hotfix patch releases like `4.1.1` still show the `4.1` spotlight once to users upgrading from `4.0.x`).
  - Fresh installs going through first-run onboarding (`onboardingStatus === 'pending'`) automatically mark the current version's highlight as seen upon exiting onboarding, avoiding back-to-back modals.
- **Preview before tagging:** Open `设置 → 关于 → 版本导览` in `npm run dev` (or capture Playwright screenshots) and get user confirmation on copy and visuals before pushing the `vX.Y.Z` tag.

## Resources That Must Be Packaged

`src-tauri/tauri.conf.json` controls app resources.

After Tauri copies resources, `src-tauri/build.rs` prunes files no longer present
in the source from the profile's `skills/`, `word/` and `licenses/` directories. Keep
these directory mappings aligned with `bundle.resources`; this prevents retired
skills from surviving incremental builds. Resource roots are watched for additions
and removals. The cleanup does not touch user-installed skills or app data.

From the repository root, validate this behavior with `cargo test --manifest-path src-tauri/Cargo.toml --test bundled-resources` (on Windows,
use `scripts/win-cargo-test.ps1 --test bundled-resources`).

Bundled skills are ordinary skill directories shipped as application resources;
they need no separate installation or per-skill registration. Keep these mappings:

```json
"resources": {
  "resources/skills": "skills",
  "resources/plugins": "plugins",
  "resources/word": "word",
  "../docs/licenses": "licenses"
}
```

The final installed app must contain all files from every configured resource
directory, including skill references and licenses. Validate against the source
directories rather than maintaining a second list of skill names.

`npm run package:check` checks all five release-version files (including the npm
lockfile root package) and resource sources. `npm run test:packaging` covers version
drift, old MSI overrides, missing licenses, modified resources and retired skills.
Resource test fixtures copy every mapping from `bundle.resources`, including plugins,
so adding a bundled resource directory does not leave the fixture incomplete.
打包工作流不传 `--version`;`release.yml` 改为核对 tag 指向提交的 `tauri.conf.json`
版本与产物版本是否一致,不一致直接失败,等价于挡住 tag/source 错配。
Do not pin `bundle.windows.wix.version`: Tauri derives MSI versions from the app
version. This follows the [Tauri WiX configuration contract](https://v2.tauri.app/reference/config/#wixconfig).

To check an extracted installer or portable layout, run:

```bash
node scripts/check-desktop-package.mjs --resources-dir /path/to/app/resources
```

This compares every mapped directory's file list and SHA-256 content against
source, including unexpected old files. 打包工作流只做编译打包,不再在 CI 里解包校验
NSIS/DMG 内容,发版前请按本节手动跑一次;portable 打包(`scripts/package-windows-portable.ps1`)
仍会复制全部资源配置并在压缩前校验暂存内容。Portable packaging also rejects an EXE
whose embedded product version differs from the requested ZIP version.

## Release Verification

### Windows desktop baseline (2026-09-18 audit)

This is a source/configuration audit, not a completed interactive certification.
The icon work and packaging/autostart fixes are not installed on the user's PC yet.

| Area | Evidence / status | Required interactive check |
| --- | --- | --- |
| Identity and version | Stable `com.zmair.kivio`; debug EXE reports Kivio Desktop / 2.9.9. Removed stale MSI 2.8.2 override; version checks run before builds. | Installed Apps, EXE properties, shortcut target after upgrade. |
| Installation scope | NSIS uses `currentUser`; portable creates no Start Menu or uninstall entry. | Clean user install, upgrade and uninstall using CI artifacts; preserve user data. |
| Resources | Installer and portable mappings include skills and licenses; full-content verification replaces presence-only confidence. | Inspect final ZIP as well as staged files. |
| Startup | Windows now reads the OS startup state on launch; unrelated settings saves and rollback do not re-enable a Task Manager-disabled entry. Explicit preference changes still apply. | Enable, disable in Task Manager, reopen app and save an unrelated setting; entry must remain disabled. |
| Single instance / tray | Activation restores the existing visible window without replacing its route; tray has Open/Settings/Quit and a tooltip. | Second launch while minimized, hidden, editing Settings and using an overlay; Quit actually exits. |
| Taskbar / window controls | Chat is resizable, not always-on-top and appears in the taskbar. Min/max/restore/close buttons and native maximized-state synchronization exist. | Alt+Tab, Alt+F4, Win+Arrow, title-bar drag/double-click; verify close-to-tray behavior matches preference. |
| DPI | Tao initializes Per-Monitor V2 awareness, with older-OS fallbacks. This does not prove every custom overlay scales correctly. | 100/150/200% scaling, mixed-DPI monitors, unplug/reconnect a monitor, no inaccessible windows. |
| Windows 11 Snap hover | **Remaining gap:** custom maximize button has no native `WM_NCHITTEST` / `HTMAXBUTTON` integration. | Implement and verify the native hover menu; do not infer support from Win+Arrow alone. |
| Update mode | **Remaining gap:** portable uses the NSIS updater and becomes an installed edition. Portable README now states this and explains manual ZIP replacement. | Separate portable update UX; interrupted download, installer failure and rollback. |
| Update trust | Windows publishes a SHA-256 companion file alongside the NSIS installer. The updater checks that digest from the matching GitHub release and locks the verified file through launch. Windows publisher signing is still pending. | Verify rejection of a modified package. Test Windows publisher trust separately once code-signing credentials are available. |
| Accessibility / appearance | Button labels and keyboard-focus styling exist; reduced-motion rules exist. Not a full accessibility pass. | Narrator, keyboard-only use, Windows contrast themes, light/dark mode and text scaling. |

Microsoft's [Snap layout guidance](https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/ui/apply-snap-layout-menu)
requires native hit testing for a custom maximize button. Implement that with a
dedicated native-window change and Windows 11 testing, not a CSS imitation.

### Application icons

Windows and macOS use different outer margins. Keep their asset generation separate:

- Windows source: `public/icon.png`, the full-canvas rounded artwork. Run
  `npm run icons:generate` to update `icons/icon.ico`, `windows-tray.png`,
  `Square*Logo.png` and `StoreLogo.png` under `src-tauri/`.
- `icon.ico` supplies the Windows executable, default window/taskbar icon and
  NSIS installer icon. It includes 16, 24, 32, 48, 64 and 256 px layers.
  Windows tray rendering uses the colored `windows-tray.png`, not the macOS template.
  `build.rs` explicitly watches `icons/` so an incremental build recompiles the
  executable's Windows icon resource after artwork changes.
- macOS retains `source-rounded.png`, `icon.icns`, the shared PNG size variants
  and `icon.png` with the existing ~80% artwork footprint. `tray-icon.png` is its
  monochrome template; the system handles menu-bar light/dark appearance.
- `npm run icons:check` regenerates into a temporary directory and verifies the
  checked-in Windows assets and required ICO sizes. 发版前请在本地跑这个检查
  (打包工作流只做编译打包,不再作为质量门运行它). Do not run an unscoped icon
  generation into `src-tauri/icons`:
  it would overwrite macOS assets with Windows margins, or vice versa.

The [Windows icon construction guide](https://learn.microsoft.com/en-us/windows/apps/design/style/iconography/app-icon-construction)
defines the baseline ICO sizes. After a Windows build, inspect the icon embedded
in the actual executable and check desktop/taskbar rendering at 100% and 150% scaling.
An existing desktop shortcut still refers to the installed executable, not a dev
build; install the new build before checking it. Refresh or recreate that shortcut
if Explorer retains an old cached icon after the executable has been updated.

### Installer contents

Before publishing or announcing installers, inspect the final artifact contents.

For macOS DMG:

```bash
mkdir -p /tmp/kivio-release-check
hdiutil attach -nobrowse -readonly -mountpoint /tmp/kivio-release-check \
  "src-tauri/target/release/bundle/dmg/Kivio Desktop_X.Y.Z_aarch64.dmg"
find "/tmp/kivio-release-check/Kivio Desktop.app/Contents/Resources" -maxdepth 5 -type f | sort
hdiutil detach /tmp/kivio-release-check
rmdir /tmp/kivio-release-check
```

For the local `.app` bundle before DMG:

```bash
find "src-tauri/target/release/bundle/macos/Kivio Desktop.app/Contents/Resources" -maxdepth 5 -type f | sort
```

For GitHub Releases:

```bash
gh release view vX.Y.Z --repo ZMGID/kivio --json url,assets
```

The release is not complete until `check-desktop-package.mjs --resources-dir`
confirms that the final installer's resource contents match the source directories.

## README format

GitHub's default landing page is **Chinese-first**, in the CC Switch README shape. Agents and humans updating the README for a release **must keep this layout**. Do not revert to the old short bilingual page (English-first header, inline “What's New” bullets, LINUX DO footer, no sponsor block, no star history).

### Files

| File | Role |
|---|---|
| `README.md` | Default. Chinese. |
| `README.en.md` | English. Same section order, same images, same links. |
| `README.zh-CN.md` | Stub that points at the two files above. Do not duplicate the body. |

Keep `README.md` and `README.en.md` in lockstep. A release bump that edits one must edit the other.

### Section order (do not reorder)

1. Centered header: `public/icon.png`, title, one-line tagline, badges (release / platform / Tauri / downloads / license), language switcher, download + 功能/帮助 + QQ **1104450740**, QQ group image.
2. Two-paragraph pitch (tray / agent / bring-your-own-key). No LINUX DO or other 友链.
3. **❤️ 赞助 / Sponsor** — `<details open>`. Table: logo 150px in the left cell (`docs/sponsors/…`), sponsor-provided copy in the right cell. Copy is the sponsor's; do not append in-app setup steps (“设置 → 供应商 → 添加驱动…”). Contact line stays GitHub Issues + QQ.
4. 为什么用 Kivio / Why Kivio
5. 截图 / Screenshots (`docs/screenshots/`)
6. 功能 / Features — link [Releases](https://github.com/ZMGID/kivio/releases) **and** `docs/releases/vX.Y.Z.md`. **This version pointer is the only README line a release should change.** Do not paste the changelog into README.
7. 热键 / Hotkeys
8. 下载安装 / Download
9. 帮助 / Help — Releases + Issues + QQ only. **Do not** list PRDs, architecture drafts, Chat Probe, packaging checklists, perf baselines, `CLAUDE.md`, or the model-adapter contract. Those stay in the repo for contributors (see 开发).
10. 快速开始 / Quick start
11. 常见问题 / FAQ (`<details>`)
12. 开发 / Development (`<details>`)
13. 贡献 / Contributing
14. **Star History** at the end — embed the committed chart `docs/star-history.svg` (refreshed by `.github/workflows/star-history.yml`). Do not use `api.star-history.com`; GitHub locked the public stargazers API and that URL now renders a “restricted access” placeholder. Then License.

### Release bump (example)

In `README.md` 功能:

```markdown
完整记录见 [Releases](https://github.com/ZMGID/kivio/releases) · 当前版本说明：[vX.Y.Z](docs/releases/vX.Y.Z.md)
```

In `README.en.md` Features:

```markdown
Full history: [Releases](https://github.com/ZMGID/kivio/releases) · current notes: [vX.Y.Z](docs/releases/vX.Y.Z.md)
```

Badges already resolve to `releases/latest`; do not hard-code the version in badge URLs.

A README-only bump is docs; 三个 `Package *` 工作流只监听会改变产物的路径
(`src/**`、`src-tauri/**`、`scripts/**` 等),所以 README / `docs/**` 提交不会重新打包。That is expected.

## Common Failure To Avoid

Do not treat "Skill files are bundled" as equivalent to "the host can parse those documents." `SKILL.md` only tells the model to use host `read`/`bash` tools. If Python or a PDF/Office CLI is missing, the agent should say so rather than inventing contents.
