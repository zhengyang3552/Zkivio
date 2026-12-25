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
   - The build hook runs `npm run build:ui`. The desktop executable shares its embedded frontend and host code with `kivio up`.
   - Verify that the desktop bundle contains no second `kivio-host` executable. Run [the process test](design/kivio-platform/standalone-host.md) against the installed main executable with `--require-ui`.
   - Build a separate Tauri-free server with `npm run build:host` only for standalone deployments.
   - Tauri packages `dist/`, configured `externalBin` files, configured `resources`, and platform icons into DMG / MSI / NSIS bundles.

GitHub release packaging (this is the official path — do not build installers locally):

0. **Confirm whether this release needs a Major Release Spotlight Modal (`重大更新专属导览弹窗`)**:
   - **Mandatory gate before bumping versions or tagging:** Always ask the user first whether this release includes a major feature or milestone update that warrants an in-app spotlight modal on first launch after upgrade (see [Major Release Spotlight Modal](#major-release-spotlight-modal)).
   - If **no** (routine fixes or minor iterations): leave `RELEASE_HIGHLIGHTS` in `src/chat/releaseHighlights/catalog.ts` without an entry matching `X.Y.Z` so users upgrade with zero modal interruption.
   - If **yes**: author the dedicated `ReleaseHighlightEntry` in `src/chat/releaseHighlights/catalog.ts` (and any custom visual in `src/chat/releaseHighlights/`), preview/screenshot it for user sign-off, and commit it **before** cutting the release tag (the modal ships inside the new version's frontend bundle).
1. Bump versions in `package.json`, `package-lock.json`, `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock`, and `src-tauri/tauri.conf.json`.
2. Write the bilingual GitHub body under `docs/releases/vX.Y.Z.md`. On the READMEs, **only** bump the version pointer in 功能 / Features (see [README format](#readme-format)). Do not restyle or replace `README.md` / `README.en.md`.
3. Commit and push `main`. Wait for `.github/workflows/ci.yml` on `main` to pass (lint / typecheck / frontend tests / Rust tests).
4. Create or move the release tag, for example:
   ```bash
   git tag -f vX.Y.Z
   git push origin main
   git push origin -f vX.Y.Z
   ```
   Pushing the `v*` tag is what starts packaging. To rebuild an existing tag after a workflow change:
   ```bash
   gh workflow run release.yml --repo ZMGID/kivio --ref main -f tag=vX.Y.Z -f ref=vX.Y.Z
   ```
   When desktop CI and SDK CI have already passed on the exact tagged commit and you only need to re-run packaging, you may pass `-f skip_checks=true` on `workflow_dispatch` to skip the `ci` and `sdk` jobs and proceed directly to `create-release` and `tauri-release` (model-database validation and tag-to-commit verification still run).
5. `.github/workflows/release.yml` builds **both** installers on GitHub Actions and uploads them to the tag's release:
   - Resolve the tag to a commit and check desktop CI and Agent SDK CI separately. A successful push run on `main` for the exact tagged SHA satisfies its corresponding check. Run any remaining suite before packaging (unless manually bypassed via `workflow_dispatch` with `skip_checks=true`). A manual build ref must resolve to the tagged commit.
   - Resolve the online model database once for both platforms. If it is unavailable, invalid, or older than the checked-in catalog, warn and validate the build ref's bundled snapshot before using it on both platforms. Never bypass model-data validation.
   - `macos-latest` (Apple Silicon / aarch64) with `--bundles dmg` → `Kivio.Desktop_X.Y.Z_aarch64.dmg`
   - `windows-latest` (x64) with `--bundles nsis` → `Kivio.Desktop_X.Y.Z_x64-setup.exe`
   - Windows extracts the NSIS installer to verify its resources, then checks and packages the portable ZIP with `scripts/package-windows-portable.ps1`. Both artifacts upload after these checks pass. Unzip `Kivio.Desktop_X.Y.Z_x64-portable.zip` and run `Kivio Desktop.exe` for portable use. In-app update still downloads the NSIS installer.
   - GitHub normalizes spaces in `productName` to dots in the asset file names.
   - The app in the DMG is **ad-hoc signed and unnotarized**. CI verifies its signature and bundled resources. On first launch, use right-click → Open, or `xattr -cr "/Applications/Kivio Desktop.app"`.
6. Watch the workflow and inspect the release assets:
   ```bash
   gh run watch <RUN_ID> --repo ZMGID/kivio --exit-status
   gh release view vX.Y.Z --repo ZMGID/kivio --json url,assets
   gh attestation verify Kivio.Desktop_X.Y.Z_x64-setup.exe --repo ZMGID/kivio --signer-workflow ZMGID/kivio/.github/workflows/release.yml
   ```
7. **Replace the CI-generated release body with hand-written bilingual notes.** The
   workflow publishes the release with a boilerplate body ("Automated macOS…");
   overwrite it to match the prior `v2.7.x` release format — title, a `## 下载 / Downloads`
   block (Windows NSIS + Windows portable zip + macOS DMG, plus the macOS ad-hoc signing and first-launch note), a
   `## 新版本亮点 / What's New` bilingual bullet list (中文 + English inline per bullet,
   matching `docs/releases/vX.Y.Z.md`, not an inline README changelog), and a `完整变更 / Full changelog: …compare/vPREV...vX.Y.Z`
   link:
   ```bash
   gh release edit vX.Y.Z --repo ZMGID/kivio --notes-file docs/releases/vX.Y.Z.md
   ```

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
in the source from the profile's `skills/`, `plugins/` and `licenses/` directories. Keep
these directory mappings aligned with `bundle.resources`; this prevents retired
skills or plugins from surviving incremental builds. Resource roots are watched for additions
and removals. The cleanup does not touch user-installed skills or app data.

From the repository root, validate this behavior with `cargo test --manifest-path src-tauri/Cargo.toml --test bundled-resources` (on Windows,
use `scripts/win-cargo-test.ps1 --test bundled-resources`).

Bundled skills are ordinary skill directories shipped as application resources;
they need no separate installation or per-skill registration. Keep these mappings:

```json
"resources": {
  "resources/skills": "skills",
  "resources/plugins": "plugins",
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
Release jobs also pass `--version "$RELEASE_TAG"` to reject a tag/source mismatch.
Do not pin `bundle.windows.wix.version`: Tauri derives MSI versions from the app
version. This follows the [Tauri WiX configuration contract](https://v2.tauri.app/reference/config/#wixconfig).

To check an extracted installer or portable layout, run:

```bash
node scripts/check-desktop-package.mjs --resources-dir /path/to/app/resources
```

This compares every mapped directory's file list and SHA-256 content against
source, including unexpected old files. Release jobs check extracted NSIS/DMG
contents; portable packaging copies all configured resource mappings and checks
the staged contents before compression. Portable packaging also rejects an EXE
whose embedded product version differs from the requested ZIP version.

## Release Verification

### Windows desktop checklist

Before signing off a Windows installer release, verify these platform areas on a target machine:

| Area | Baseline behavior | Required interactive check |
| --- | --- | --- |
| Identity and version | Stable `com.zmair.kivio`; `package:check` verifies all 5 version files and no stale MSI override. | Installed Apps, EXE properties, shortcut target after upgrade. |
| Installation scope | NSIS uses `currentUser`; portable creates no Start Menu or uninstall entry. | Clean user install, upgrade and uninstall using CI artifacts; preserve user data. |
| Resources | Installer and portable mappings include `skills/`, `plugins/` and `licenses/`; full SHA-256 verification runs in CI. | Inspect final ZIP as well as staged files. |
| Startup | Windows reads the OS startup state on launch; unrelated settings saves do not re-enable a Task Manager-disabled entry. | Enable, disable in Task Manager, reopen app and save an unrelated setting; entry must remain disabled. |
| Single instance / tray | Activation restores the existing visible window without replacing its route; tray has Open/Settings/Quit and a tooltip. | Second launch while minimized, hidden, editing Settings and using an overlay; Quit actually exits. |
| Taskbar / window controls | Chat is resizable, not always-on-top and appears in the taskbar. Min/max/restore/close buttons and native maximized-state synchronization exist. | Alt+Tab, Alt+F4, Win+Arrow, title-bar drag/double-click; verify close-to-tray behavior matches preference. |
| DPI | Per-Monitor V2 awareness initialized by Tao. | 100/150/200% scaling, mixed-DPI monitors, unplug/reconnect a monitor. |
| Windows 11 Snap hover | Custom maximize button has no native `WM_NCHITTEST` / `HTMAXBUTTON` integration yet. | If implemented, verify the native hover menu directly on Windows 11. |
| Update mode & trust | Windows publishes a SHA-256 companion file alongside the NSIS installer; the updater verifies the digest before launch. Portable upgrades via manual ZIP replacement or NSIS installer. | Verify rejection of a modified package; test Windows publisher trust separately once code-signing credentials are available. |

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
  checked-in Windows assets and required ICO sizes. CI and both release platforms
  run this check. Do not run an unscoped icon generation into `src-tauri/icons`:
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

1. Centered header: `public/icon.png`, title, one-line tagline, badges (release / platform / Tauri / installer / downloads / license), language switcher + release notes link (`docs/releases/vX.Y.Z.md`) + changelog link, quick navigation bar + QQ **1104450740**, and hero screenshot (`docs/screenshots/chat-client.png`).
2. Short pitch paragraph.
3. **❤️ 赞助 / Sponsor** — `<details open>`. Table with logo (`docs/sponsors/…`) in the left cell and sponsor-provided copy in the right cell. Contact line stays GitHub Issues + QQ.
4. Feature sections (`1.` Local Multi-CLI Orchestration → `2.` Pure Rust Built-in Agent & Benchmarks → `3.` Resident Bots, IM Channels & Automations → `4.` Optional Desktop Auxiliary Tools).
5. 下载与安装 / Download & Installation + 快速开始 / Quick Start.
6. 默认热键 / Default Hotkeys.
7. 独立运行 Kivio / Standalone server (`kivio up`).
8. 本地开发 / Development (with collapsible `<details>` for Dev isolation, architecture links, and FAQ).
9. 社区与贡献 / Community & Contributing (Issues + PRs + QQ group card).
10. **Star History** at the end — embed the committed chart `docs/star-history.svg` (refreshed by `.github/workflows/star-history.yml`). Do not use `api.star-history.com`; GitHub locked the public stargazers API and that URL renders a restricted placeholder. Then License.

### Release bump (example)

In the centered header of `README.md`:

```markdown
**简体中文** · [English](README.en.md) · [发行说明](docs/releases/vX.Y.Z.md) · [更新日志](https://github.com/ZMGID/kivio/releases)
```

In the centered header of `README.en.md`:

```markdown
[简体中文](README.md) · **English** · [Release Notes](docs/releases/vX.Y.Z.md) · [Changelog](https://github.com/ZMGID/kivio/releases)
```

Badges already resolve to `releases/latest`; do not hard-code the version in badge URLs.

A README-only bump is docs; `.github/workflows/ci.yml` skips `**.md` / `docs/**` / `LICENSE` and will not run the quality job. That is expected.

## Common Failure To Avoid

Do not treat "Skill files are bundled" as equivalent to "the host can parse those documents." `SKILL.md` only tells the model to use host `read`/`bash` tools. If Python or a PDF/Office CLI is missing, the agent should say so rather than inventing contents.
