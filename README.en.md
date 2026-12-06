<div align="center">

<img src="public/icon.png" width="120" height="120" alt="Zkivio">

# Zkivio

### An enhanced community fork of Kivio: a screen-level AI assistant

[![Release](https://img.shields.io/github/v/release/zhengyang3552/Zkivio?style=flat-square&color=4f46e5&label=release)](https://github.com/zhengyang3552/Zkivio/releases/latest)
[![Platform](https://img.shields.io/badge/platform-Linux-blue?style=flat-square)](https://github.com/zhengyang3552/Zkivio/releases)
[![Upstream](https://img.shields.io/badge/upstream-ZMGID%2Fkivio-8b5cf6?style=flat-square)](https://github.com/ZMGID/kivio)
[![Tauri](https://img.shields.io/badge/built%20with-Tauri%202-orange?style=flat-square)](https://tauri.app/)
[![Downloads](https://img.shields.io/github/downloads/zhengyang3552/Zkivio/total?style=flat-square)](https://github.com/zhengyang3552/Zkivio/releases/latest)
[![License](https://img.shields.io/badge/license-GPL--3.0-blue?style=flat-square)](LICENSE)

[中文](README.md) · **English** · [Changelog](https://github.com/zhengyang3552/Zkivio/releases)

[Download](https://github.com/zhengyang3552/Zkivio/releases/latest) · [Features](#features) · [Upstream](#relationship-with-upstream) · [Help](#help) · QQ **1104450740**

<img src="docs/screenshots/qq-group.png" width="220" alt="Zkivio QQ group 1104450740">

</div>

Lives in the tray. Hotkeys translate typing, selection, or what's on screen; capture a region and ask. The client is a full agent: tools, sub-agents, Skills, MCP, knowledge base, multi-model replies.

No account, no relay: requests go straight to your own provider, and data stays on this machine. No telemetry.

## Relationship with upstream

Zkivio is a **secondary-development (enhanced) fork** of [Kivio](https://github.com/ZMGID/kivio), maintained independently by the community. It is **not an official upstream release**.

- **Baseline** — upstream `main` (currently v4.0.6, `9eaf091d`). General upstream fixes and features arrive through periodic merges of `upstream/main`; platform and packaging changes are maintained here.
- **App identity** — the in-app name is still **Kivio Desktop** and the bundle identifier is `com.zmair.kivio`, identical to upstream, so existing settings, conversations, and skills keep working without migration.
- **Feedback** — report problems in [Zkivio Issues](https://github.com/zhengyang3552/Zkivio/issues), not in the upstream repository.

### What this fork maintains

- **Desktop integration** — Wayland global hotkeys and capture through xdg-desktop-portal, X11 support, selection translation via the PRIMARY selection
- **Distro packaging** — `.deb` / Arch `.pkg.tar.zst` / AppImage / Nix / portable `tar.gz`; system packages install to `/opt/kivio-desktop`
- **apt repository** — hosted on GitHub Pages, so `apt upgrade` picks up new builds
- **Platform fixes** — offline OCR `tar.gz` extraction path, Wayland permission page wiring, platform-aware runtime size assertions

## Why Kivio

Text on screen, a captured region, and coding CLIs you already installed do not need three apps. Kivio keeps them in one tray process: hotkeys anywhere, your own providers.

- **One loop, many hosts** — built-in Agent, research-only Kivio Chat, and local external CLIs (Claude Code, Codex, Cursor, OpenCode, Gemini, Kimi, Pi, Hermes, Grok, DeepSeekRuntime) share the same chat UI
- **Screen tools** — quick, selection, screenshot, and in-place replace translation; Lens freezes the display, lets you ask and annotate, and can hand the thread back to chat
- **Bring your own keys** — OpenAI Chat Completions / Responses, Anthropic, Gemini, Grok (xAI Responses). Translator, screenshot, Lens, and each conversation can use a different model
- **Extensions** — Skills, MCP, knowledge base, sub-agents, plugins, connectors; a right dock with file tree, Git, and a terminal
- **Three platforms** — macOS (Apple Silicon), Windows 10 / 11, and Linux (x86_64: .deb / Arch / AppImage / Nix / portable), built with Tauri 2

## Screenshots

| Chat | Settings |
| :--: | :------: |
| ![Chat](docs/screenshots/chat-client.png) | ![Settings](docs/screenshots/settings.png) |

<p align="center">
  <img src="docs/screenshots/lens-formula-extraction.gif" width="760" alt="Lens formula extraction">
</p>

<p align="center">
  <img src="docs/screenshots/screenshot-translation.png" width="760" alt="Screenshot translation">
</p>

## Features

Full history in [Releases](https://github.com/zhengyang3552/Zkivio/releases) · [v4.0.6 release notes](docs/releases/v4.0.6.md)

### Chat & agent

- Tool loop, sub-agents, Skills, MCP, knowledge base, attachments; one question, many models
- Three runtimes: Kivio Agent (full tools), Kivio Chat (search / fetch / knowledge base, read-only), external CLI
- Hand a conversation to Claude Code, Codex, Cursor, OpenCode, Gemini, Kimi, Pi, Hermes, Grok, or DeepSeekRuntime if they are installed
- Import native CLI sessions (pinned to the original CLI and working directory)
- Media studio: generate images and videos; video results and creation details load the first frame before playback, without autoplay
- Progressive SVG previews in chat: `svg` blocks and SVG-only `html` blocks render during generation, with a source toggle and the last picture preserved for unfinished tags, attributes, or character entities, including Markdown-added trailing newlines. Ordinary HTML pages remain sandboxed previews after generation ends

### Translate & Lens

- Quick, selection, screenshot OCR, and in-place replace translation
- Lens: freeze the screen, select a region, ask, annotate (arrow / rect / mosaic), send the thread back to chat
- OCR: a cloud vision model by default, or the optional offline RapidOCR pack (fully offline, PP-OCRv6 medium, 50 languages)

### System

- Global hotkeys (remappable, conflict-aware), tray, light / dark
- Usage stats, lifecycle hooks, optional chat-window keep-alive (hide instead of destroy)
- Wayland hotkeys and capture go through xdg-desktop-portal (usually present on GNOME / KDE); X11 works directly
- Computer control: installation/update progress survives page navigation in the same window; completion refreshes tool status, and failures remain visible for retry
- Page tasks: skill and plugin installs, model downloads, media submissions, native-session imports, conversation-library batch actions, and archive / delete / export continue in the same window. Returning shows progress, results, or failures; an in-flight operation cannot be submitted twice. This frontend state lasts for the current window; it is not application-restart recovery
- Editor drafts: note and automation saves continue across navigation. Notes snapshot editor text before navigation so delayed change notifications cannot lose trailing edits. Assistants write only on explicit Save; retired callbacks cannot clear or replace another editing session
- TinyFish authorization: leaving cancels the current flow. A new visit accepts only the new authorization result, never credentials from a retired flow

### Themes

- Settings → **Themes** independently manages appearance mode, translucent sidebars, and the theme library. Twelve built-ins each include light and dark palettes: Neutral, Warm, Cool; Graphite, Blossom, Grove, Ocean, Ember, and Iris adapted from T3 Code palettes; plus White, Nord, and Solarized. The original nine palettes are unchanged
- Theme cards show light/dark thumbnails and support arrow-key preview selection. Duplicate a built-in theme to edit grouped surfaces, text/borders, accents, and danger colors with synchronized color pickers and HEX inputs. Preview leaves the current interface unchanged; save, then choose Apply theme
- Editor drafts survive navigation between settings pages, and failed saves can be retried. Deleting the active custom theme restores Neutral. Themes are stored with local settings and included in settings backups
- JSON sharing: version `1` contains `theme` with `name`, `light`, and `dark`; both palettes require all 17 color fields as `#RRGGBB`. Import creates a new ID rather than overwriting a same-name theme. Arbitrary CSS is not supported
- Interface surfaces and text use semantic theme colors across chat, cards, menus, Markdown diagrams, automation canvases, usage statistics, Lens controls, image viewers, and knowledge-base settings. Screenshot pixels, brand icons, syntax highlighting, and status indicators retain their own colors
- On refresh, the first frame restores the last applied palettes before the app bundle and backend settings load. The paint cache stores colors only, never providers or credentials

## Hotkeys

These are the release defaults. You can change them in Settings.

| Action | macOS | Windows | Linux |
|---|---|---|---|
| Open chat | `⌘⇧K` | `Ctrl+Shift+K` | `Ctrl+Shift+K` |
| Quick translate | `⌘⌥T` | `Ctrl+Alt+T` | `Ctrl+Alt+T` |
| Screenshot translate | `⌘⇧A` | `Ctrl+Shift+A` | `Ctrl+Shift+A` |
| Selection translate | `⌘⇧T` | `Ctrl+Shift+T` | `Ctrl+Shift+T` |
| Replace translate | `⌘⇧R` | `Ctrl+Shift+R` | `Ctrl+Shift+R` |
| Lens | `⌘⇧G` | `Ctrl+Shift+G` | `Ctrl+Shift+G` |
| Annotate screenshot | `⌘⇧S` | `Ctrl+Shift+S` | `Ctrl+Shift+S` |
| Close chat | `⌘⇧W` | `Ctrl+Shift+W` | `Ctrl+Shift+W` |

## Download

### Requirements

- **macOS**: Apple Silicon (the DMG is ad-hoc signed and unnotarized)
- **Windows**: Windows 10 / 11 (Edge WebView2; usually already installed)
- **Linux**: x86_64, mainstream distributions (Debian / Ubuntu / Mint, Fedora / RHEL, Arch / Manjaro, ...)

Get the latest from [Releases](https://github.com/zhengyang3552/Zkivio/releases/latest); all three platforms share the same version:

- macOS: `Kivio.Desktop_*_aarch64.dmg`
- Windows installer: `Kivio.Desktop_*_x64-setup.exe`
- Windows portable: `Kivio.Desktop_*_x64-portable.zip`
- Debian / Ubuntu / Mint: `kivio-desktop_*_amd64.deb`
- Arch / Manjaro: `kivio-desktop-*-x86_64.pkg.tar.zst`
- AppImage: `kivio-desktop-*-x86_64.AppImage`
- NixOS: `kivio-desktop-bin-*-nix/` (closure export + derivation)
- Linux portable: `Kivio_*_linux_x64.tar.gz` (extract and run)

On first launch on macOS, right-click → Open, or:

```bash
xattr -cr "/Applications/Kivio Desktop.app"
```

macOS needs **Accessibility** and **Screen Recording** permissions.

**Debian / Ubuntu / Mint users should use the apt repository** — configure once, then `apt upgrade` picks up new versions:

```bash
curl -fsSL https://zhengyang3552.github.io/Zkivio/key.gpg \
  | sudo gpg --dearmor -o /usr/share/keyrings/kivio-desktop.gpg
echo "deb [signed-by=/usr/share/keyrings/kivio-desktop.gpg] https://zhengyang3552.github.io/Zkivio/ ./" \
  | sudo tee /etc/apt/sources.list.d/kivio-desktop.list
sudo apt update && sudo apt install kivio-desktop
```

> The repository was renamed from `kivio-linux` to `Zkivio`, so the Pages base URL changed and the old `.../kivio-linux/` source no longer resolves. If you configured the old source, re-run the commands above to overwrite `kivio-desktop.list`; installed packages and local data are unaffected.

On Wayland, the first global-hotkey or capture request asks xdg-desktop-portal for permission. Follow the onboarding wizard to add a provider.

## Help

- [Changelog](https://github.com/zhengyang3552/Zkivio/releases) — downloads and highlights
- [Issues](https://github.com/zhengyang3552/Zkivio/issues)
- QQ group **1104450740**

## Quick start

1. Install from [Zkivio Releases](https://github.com/zhengyang3552/Zkivio/releases/latest) (Debian / Ubuntu / Mint users: apt repository above) and finish onboarding (provider + hotkeys).
2. **Add a provider**: Settings → Providers → Add → pick a preset or custom endpoint. Enter an API key.
3. **Chat**: `⌘⇧K` / `Ctrl+Shift+K`, pick a model, send. Switch to a local CLI from the runtime picker when you need one.
4. **Screen**: use a translate hotkey or Lens; on Wayland, grant the portal permission on first use.

## FAQ

<details>
<summary><strong>Do I need an account? Where is my data?</strong></summary>

No account is required. API keys live in local `settings.json`. Conversations, knowledge bases, and notes live under the app data directory:

- macOS: `~/Library/Application Support/com.zmair.kivio`
- Windows: `%APPDATA%\com.zmair.kivio`
- Linux: `$XDG_DATA_HOME/com.zmair.kivio` (usually `~/.local/share/com.zmair.kivio`)

No telemetry; requests go only to the provider you configure.

</details>

<details>
<summary><strong>Which external CLIs are supported?</strong></summary>

If they are installed: Claude Code, Codex, Cursor, OpenCode, Gemini, Kimi, Pi, Hermes, Grok, DeepSeekRuntime. Availability is probed on the machine; model catalogs load lazily for the selected CLI.

Inside a local CLI chat opened by Kivio you can ask Codex to "have Antigravity review the working-tree changes and report back". The CLI can call Kivio-server's `delegate_task` directly; use `orchestrator_capabilities` to inspect available agents and models. Sub-tasks notify the parent conversation on completion, and `task_status` returns text or a JSON-Schema-validated result.

To list the on-demand catalog for the current session, pass `{"query":"","names_only":true}` to `tool_search`, then query a specific name for parameters. The catalog also covers threads and message queues, schedules and workflows, projects and Git worktrees, attachments and user interaction, GitHub issues/PRs/CI, web previews, and local devices; it follows session permissions and enabled services.

</details>

<details>
<summary><strong>Hotkeys or capture do not work on Wayland?</strong></summary>

Global hotkeys and capture are provided through xdg-desktop-portal (usually present on GNOME / KDE). Make sure the portal service is running and Kivio is allowed in system settings; X11 sessions do not need it. After switching compositors, trigger the permission prompt again.

</details>

<details>
<summary><strong>Why can’t I continue an imported CLI chat with another CLI?</strong></summary>

Import is a display snapshot. The history still belongs to the original CLI. Continuation uses that CLI’s native session and stays on the original working directory. See [ADR-0001](docs/adr/0001-imported-cli-conversations-stay-on-their-cli.md) and [ADR-0002](docs/adr/0002-imported-history-is-a-snapshot.md).

</details>

<details>
<summary><strong>How does this relate to upstream Kivio? Can I mix installers?</strong></summary>

Zkivio is built from upstream Kivio sources and keeps the same app identifier, but all three platform builds are produced by this repository. Do not mix them with upstream Kivio installers. Report problems in this repository.

</details>

## Development

<details>
<summary><strong>Environment and commands</strong></summary>

You need Node.js 20.19+ (a version supported by ESLint), npm, Rust, and Tauri 2 Linux dependencies (webkit2gtk-4.1 etc.). On macOS the OCR sidecar also needs Swift.

```bash
npm install
npm run dev          # Kivio Dev (builds the Swift sidecar on macOS)
npm run build:dev    # Package Kivio Dev
npm run build        # Package the release app
npm run dev:ui       # Vite only
npm run lint
npm run typecheck
npm test
```

Kivio Dev uses its own app identifier (`com.zmair.kivio.dev`), settings, conversations and provider credentials. Configure a model in Dev before running a live chat probe. Run `npm run probe:e2e -- --list` to list external CLI scenarios. [Probe guide](docs/chat-probe.md)

Lint configuration is in [`eslint.config.mjs`](eslint.config.mjs). `@shadcn/lint` is registered without enabling new rules; add chosen `shadcn/*` rules in its `rules` object. See the [available rules](https://github.com/shadcn-ui/lint#rules) and [configuration examples](https://github.com/shadcn-ui/lint/blob/main/docs/design-systems.md).

Rust tests:

```bash
cargo test --manifest-path src-tauri/Cargo.toml
```

Chat-protocol types are generated from Rust. After a protocol change:

```bash
npm run protocol:generate
npm run protocol:check
```

</details>

<details>
<summary><strong>Architecture</strong></summary>

The desktop UI uses React 18, Vite and Tailwind and calls the Rust backend through Tauri IPC. Built-in chat, automation and OMP subagents share the Kivio Agent SDK tool loop. External CLIs run through their own protocol adapters and stream results into the same chat UI. See the [architecture overview](docs/ARCHITECTURE.md).

- Live chat uses the versioned `chat-protocol` (`npm run protocol:check` verifies generated types)
- Provider adapters: OpenAI Chat, Anthropic Messages, Gemini, OpenAI Responses (including xAI Grok)
- Settings in `settings.json` (including API keys); conversations under `conversations/`; crash drafts in a JSONL journal
- Linux specifics: Wayland hotkeys and capture go through xdg-desktop-portal (`src-tauri/src/linux_portal.rs`); selection translation reads the PRIMARY selection

Development conventions: [Engineering standards](docs/engineering-standards.md).

</details>

## Model database updates

Model metadata is maintained in the public [kivio-models](https://github.com/ZMGID/kivio-models) repository. Use **Settings → About → Check for updates → Update model database** to refresh model names, context limits, capabilities, and reference pricing without upgrading the app. Successful updates apply to future requests and preserve custom settings. Startup does not download updates; failed downloads leave the existing database intact.

Upstream release builds automatically fetch the latest compatible database and bundle the same pinned snapshot on macOS and Windows. For development, use `npm run models:check` to validate bundled data or `npm run models:sync` to refresh it. Append `-- --ref <model repository commit SHA>` to pin the source. Set `GITHUB_TOKEN` or specify a commit SHA if the GitHub API is rate-limited. See the model repository README for editing and versioning instructions.

## Contributing

[Issues](https://github.com/zhengyang3552/Zkivio/issues) and PRs are welcome. Before a PR, please run:

- `npm run lint`
- `npm run typecheck`
- `npm test`

Open an issue first for larger features. Tracker conventions: [docs/agents/issue-tracker.md](docs/agents/issue-tracker.md).

Packaging, the apt repository, and Wayland / X11 adaptation are maintained here.

## Star History

[![Star History Chart](https://api.star-history.com/chart?repos=zhengyang3552/zkivio&type=date&legend=top-left)](https://www.star-history.com/?repos=zhengyang3552%2Fzkivio&type=date&legend=top-left)

## License

[GPL-3.0-or-later](LICENSE) © ZM (upstream Kivio). Secondary-development changes in this repository are released under the same license.
