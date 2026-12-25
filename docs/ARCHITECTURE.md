# Kivio architecture

The [Kivio platform proposal](./design/kivio-platform/README.md) covers the independent coding agent, CLI orchestration, Bots and multi-device execution. See the [source comparison](./research/kivio-platform-2026-12-12.md) for the original baseline and [stage 2](./design/kivio-platform/stage-2.md) for the implemented changes and outstanding device checks.

This document describes the implemented ownership structure and its intended rules. Product terminology and invariants remain defined by [`CONTEXT.md`](../CONTEXT.md) and the ADRs in [`docs/adr`](./adr).

## Composition and dependency direction

The [native entry point](../src-tauri/src/main.rs) routes CLI commands before initializing the desktop shell. The desktop binary shares one copy of the host and embedded React app between both modes. The [standalone host](./design/kivio-platform/standalone-host.md) builds separately without desktop dependencies. Feature code depends on another feature only through that feature's `public/*` interface; implementation files are not cross-feature APIs.

```text
React entry / Tauri commands
  ├─ Chat public interfaces       → chat implementation
  ├─ Settings public interfaces   → settings implementation
  ├─ Lens                         → capture/request/history owners
  ├─ Automation                   → definition/run owners
  ├─ Scheduled tasks              → task/run owner + scheduler
  └─ shared UI + platform adapters

AppState (composition root)
  ├─ ChatRuntimeState (kivio-host-core) + ResourceSessions
  ├─ ChatProtocolState + ChatInteractionState + SideAskState
  ├─ ExternalDiscoveryState + LiveSessionRegistry
  ├─ ProviderRuntimeState + background registries
  ├─ LensRuntimeState
  ├─ AutomationRunState
  ├─ MCP runtime state
  └─ Settings persistence gate + platform focus owner

Managed beside AppState:
  ├─ ConversationRepository
  ├─ PopoutCreation (desktop windows only)
  ├─ ScheduledTasks (`scheduled_tasks`)
  ├─ Bots (`bots`)
  ├─ ImGateway (`im`)
  └─ RemoteWebGateway (`remote_web`)
```

`architecture-boundaries.json` declares logical Modules and their roles. `npm run architecture:check` resolves static, type-only, re-exported and literal dynamic TypeScript imports. It checks both the file graph and the graph aggregated by declared Module, reports an exact edge witness for every Module cycle, and rejects adapter-to-feature and other disallowed reverse edges. Cross-feature edges must target a `public/*` module, except at the explicit composition roots (`App.tsx`, `main.tsx`, `RemoteWebGate.tsx`, `browserDefaults.ts`, and `chat/Chat.tsx`). Unmapped source paths fail closed. The temporary violation baseline is empty; a green graph proves dependency direction, not platform behavior.

## Execution ownership

- An interactive action belongs to the environment and view generation captured before its first asynchronous step. Desktop and Web discard stale completions, including after a round trip to another environment. A route upgrade within the same environment preserves the view.
- Only the holder of the data directory lock loads scheduled work and the orchestration queue for recovery. A desktop attached to an existing daemon uses request-specific local proofs. The native host retains the long-lived credential.
- HTTP and WebSocket RPC share command admission in `crates/kivio-remote/src/remote_web/server/receipts.rs`. A scoped SQLite reservation precedes dispatch. A missing reply triggers status lookup where supported. The conversation repository supplies evidence of saved input independently of model completion.
- The optional `kivio-agent-sdk/coding` feature owns file operations and foreground execution. Hosts supply authorized path resolution, process policy and persistence. The desktop and standalone consumer run the same coding replay.
- [Host core](../crates/kivio-host-core/src/lib.rs) owns directory leases, private file primitives, SQLite open helpers, the shell event log, command receipts and the SDK-backed turn controls. The desktop and daemon use the same crate. CI builds it separately on Linux and checks its dependency tree for desktop libraries.
- Workspace domain crates [kivio-providers](../crates/kivio-providers/src/lib.rs), [kivio-chat-core](../crates/kivio-chat-core/src/lib.rs), [kivio-external-agents](../crates/kivio-external-agents/src/lib.rs), [kivio-tools](../crates/kivio-tools/src/lib.rs), [kivio-work](../crates/kivio-work/src/lib.rs), [kivio-im](../crates/kivio-im/src/lib.rs) and [kivio-remote](../crates/kivio-remote/src/lib.rs) hold the non-Tauri, zero-keyring model/auth/usage/search protocols, chat storage/projection/knowledge-base/context kernels, external CLI adapters, native tools/MCP/plugins/skills runtimes, bots/automation/scheduled-tasks/peer-handoff work domains, 13-platform IM gateway, and Remote Web / Kivio Link host gateway behind narrow host callback traits. `src-tauri` retains thin command wrappers, desktop glue and host-bridge implementations.
- `ChatRuntimeState::admit_reply` registers a generation and run under one lock. `ChatReplyGuard` releases both. [External replies](../src-tauri/src/chat/commands/external_reply.rs) and [background replies](../src-tauri/src/chat/commands/background_reply.rs) belong to Chat. Adapters report native delivery and stream events. Chat saves the result before publishing completion. Cancellation before delivery releases the session. Cancellation during delivery drains partial output for persistence.
- [Startup](../src-tauri/src/host_startup.rs) checks directory ownership before recovery. The shell store derives its path from the owner and checks a revocable write permit when accepting commands, appending events and committing receipts. The [shared lifecycle](../src-tauri/src/host_lifecycle.rs) requests exit on ownership loss. The desktop UI handles it through Tauri. Both builds of `kivio up` handle it through Tokio.
- [Scheduled work](../crates/kivio-work/src/scheduled_tasks/execution.rs) uses a host interface for prechecks, dispatch and notification. Interrupts address the originating send reservation. Promoted jobs keep this identity and children inherit it from their parent. A late cancel cannot stop a replacement send. Explicit conversation-wide stops retain their wider scope.
- Peer imports reserve a persistent receipt on the incoming link before cloning or creating a conversation. A missing final response keeps the import unconfirmed across restarts. A scheduled run receipt references one task and run, so a lookup cannot accidentally return a later run.
- HTTP and WebSocket use the same shell bootstrap. Incremental conversation reads use the published index's ID positions. A missing update cannot by itself authorize deleting the client's row.

## Frontend owners

- In `src/environment-runtime/`, the registry owns account and route membership. A supervisor owns the connection for one environment. The driver cancels losing attempts. Signed assets are scoped to the verified session. The private store serializes updates within one client and checks the credential being renewed before replacing it.
- `shellState.ts` validates the host and applies snapshots and ordered deltas before advancing the acknowledged sequence. `session.ts` batches those acknowledgements for transport. A gap requires a new snapshot. Desktop and Web refresh conversation and Bot lists after synchronization, including recovery without another live event. See the [failure scenarios and tests](design/kivio-platform/stage-2.md#多设备开发前的稳定性检查).

- `src/chat/routeContract.json` is the shared Chat route vocabulary and conformance corpus. `routeCodec.ts` consumes it at runtime; Rust embeds the same declaration for persisted-window restoration. `browserRoute.ts` reads the DOM, `persistence.ts` owns ordered/retryable storage migration, and `conversationTransitionStore.ts` owns the navigation generation that gates asynchronous UI commits without cancelling background execution.
- `src/chat/hooks/useComposerDraft.ts` owns the complete draft used before a conversation exists. The Chat navigation controller controls route-load and popout commit rights. Conversation preparation owns ordered draft patches and returns a recoverable partial conversation on failure. The execution owner holds send claims, in-flight identity, optimistic messages and run generations. Send, run-command, stream-lifecycle, queue, interaction-inbox and popout owners coordinate outcomes and cleanup; run-display modules project stream and tool events. `Chat.tsx` composes these interfaces and renders the page rather than maintaining a second run-terminal authority.
- `src/lens/useLensHistory.ts` owns Lens history ordering, de-duplication, persistence and image eviction.
- `src/lens/useLensSessionCoordinator.ts` owns Lens capture readiness, opening and request generations, cancellation and stale-response isolation. The content controller combines conversation, selection, annotation, translation, history and session owners behind open/hide/restore/handoff transitions; bar motion remains separately owned. History owns image commitment, thumbnails and latest completed-turn snapshots. Closing first conceals the surface, then commits content cleanup only after native hide succeeds; a failed hide restores the same opening. OS window animation timing, canvas and viewport layout remain in the Lens page.
- `src/chat/public/*` and `src/settings/public/*` are deliberately small contracts. They are not general barrels. `src/settings/public/im.ts` exposes the IM channel hooks and `BotImSection` for Bot settings without leaking Settings internals into Chat.
- `src/components/i18n.ts` owns application-wide language selection and translations; Settings edits the language through its canonical/draft state and passes the current draft language to embedded Chat-owned views. Chat and Onboarding do not reach through Settings for i18n.
- `src/styles/app.css` is the ordered stylesheet composition root. Global tokens stay in `index.css`; Chat, Settings, Notes and shared window surfaces own separate files. Their import order preserves the previous cascade.

Large shell components may remain large when they are composition code. New stateful behavior belongs in an owner module with a behavioral interface and lifecycle tests, rather than another cluster of shell-local state/effects.

## Settings authority

Rust owns persisted settings defaults, migration, canonicalization and the process-scoped `{ epoch, revision }` sequence. Reads and every successful write return a canonical snapshot; full saves and imports must submit the version on which the edit began, are checked before runtime side effects, and use the same version again for the final CAS. Lightweight mutations remain narrow operations and return the advanced snapshot. All durable settings writes emit the version-only `kivio-settings-changed` event; per-webview caches accept snapshots monotonically and revalidate on window activation. A settings transaction durably persists the canonical value before materializing external CLI configuration. A durable-save failure restores the store's in-memory cache, while a later materialization failure restores both the durable store and external configuration.

Settings UI state separates the backend canonical snapshot, the acknowledged editing buffer, the current draft and visible merge conflicts. Provider and MCP collections merge by entity identity; plugin-managed MCP rows always follow the backend snapshot. Backend normalization advances the canonical baseline while UI-only placeholder rows remain in the editing buffer. Same-field or delete/edit conflicts retain the draft and block automatic overwrite until the user changes the conflicting value. UI code may validate presentation concerns immediately, but it does not define persisted fallback models, onboarding migration, OCR privacy defaults, provider API-format normalization or prompt-cache migration.

`SettingsEditorController` owns the editable snapshot lifecycle, autosave queue, conflict handling and close-before-flush contract. Import stops if a preceding draft save fails; navigation out of Settings waits for a successful flush. Onboarding restart owns its flush/narrow-write/reflush sequence and never navigates over an unresolved draft. OCR/update downloads, permissions, memory editing, shortcut recording, provider-catalog fetches, backup and provider modal state have separate owners. Local navigation, presentation and read-only loads remain in the page.

## Backend state owners

The desktop and server install the same `AppState` through the [host interface](../src-tauri/src/host.rs). It exposes no public mutable lock or atomic fields. The [state ownership inventory](./architecture-state-ownership.md) records each migrated field, its callers, lifecycle and lock order. Its private owners include:

- Chat runtime owns parallel generations, reply reservations, steering/follow-up input and creation coordination. Run completion retires only its own generation; the last run or explicit conversation cancellation clears pending input. Chat protocol owns replay and live subscribers. The agent loop receives a narrow model-execution port rather than the whole `AppState`.
- Chat interactions own pending approvals, session consent, user prompts and answered structured content. Validation and one-shot removal happen atomically.
- External-agent discovery owns bounded caches and single-flight probes; live sessions own reuse, idle eviction and shutdown. The in-process Lens-to-Chat mailbox retains requests until an owner acknowledges them. Release and expiring, renewable leases make unfinished requests claimable after a renderer disappears. This is at-least-once delivery within one backend process, not durable cross-process or exactly-once delivery.
- Provider runtime owns key failover and learned endpoint capabilities. Native background commands and external CLI background tasks have separate registries with explicit completion, cancellation and exit behavior. Request Debug owns its bounded memory buffer and existing disk mirror.
- Lens owns busy acquisition/recovery, open sequence and grace period, selection, reset payload, freeze-frame identity, captured images and request-generation validity. Image registration carries the session sequence captured before the slow OS operation, so closing and immediately reopening cannot admit a late image from the previous session.
- Automation owns active/cancelled run indexes. Starting a run atomically enforces duplicate and concurrency limits; stale cleanup cannot remove a newer run. Cross-domain Chat/agent coordination lives in `automation::application` and reaches Chat cancellation/activity only through narrow ports; neither the runner nor the tool adapter receives `AppState`.
- Scheduled tasks (`scheduled_tasks::ScheduledTasks`, managed beside AppState) own task definitions, run history, OS file watchers (`FileWatch`), webhook pre-filters, and the scheduler loop; they share nothing with Automation. Each task is bound to one conversation, resolved at save time (`scheduled_tasks::save_task` creates it when the editor asks for a new one). A run sends its prompt through Chat's normal send transaction (`chat::commands::send::send_user_message_when_idle`), which waits on `ChatRuntimeState`'s idle signal and then takes the same atomic send reservation as a user send, so a scheduled prompt queues behind a running reply instead of failing. Fires late beyond the task's configurable grace period (default 30 minutes, legacy tasks 5 minutes) are recorded as skipped, not sent.
  - A claimed run uses one definition revision for both prompt and conversation. Durable edits, pause and deletion cancel waiting runs under the same task lock; acquiring Chat's idle reservation and passing owner admission marks the start of sending, after which the reply may complete. The recursive-tool guard begins at admission and ends before Chat releases its reservation, never while an ordinary user reply has a schedule queued behind it. Deleted tasks reject late history writes, and old definitions cannot disable or clear errors on replacements.
  - `scheduled_tasks_snapshot` reads definitions and all active runs under the owner's locks. Frontend subscription starts listening before loading that snapshot, reconciles concurrent events, and restores active labels after a window reopens. Calendar rules extend their search past a DST gap instead of completing the recurring task. Storage treats only missing files as empty: other read errors abort loading; corrupt JSON/UTF-8 must be backed up successfully before replacement, including run history.
- MCP owns the session pool and persisted tool snapshots. `McpManager` receives a narrow immutable configuration and persistence interface rather than `AppState`; the outer pool lock is never held across transport handshake work.
- IM Gateway (`im::ImGateway`, managed beside `AppState`; see [IM channels](./im-channels.md)) owns the global channel registry (`im/im.sqlite`), local private credential store (`im/credentials/*.json`), active adapter transports (13 zero-public-IP platforms: Feishu, WeCom, WeChat iLink, QQ Bot v2, Telegram, DingTalk Stream, Discord Gateway v10, Slack Socket Mode, OneBot v11, KOOK Gateway v3, Mattermost WS v4, Matrix v3 `/sync`, and macOS iMessage), inbound debouncer, group context ring buffer, per-chat rate limiter, local T2I Markdown card renderer (reusing `html_render`), optional voice STT, QR onboarding sessions, pairing approvals, and real-time `ChatProtocolEvent` streaming/approval bridging. Each channel belongs to one Bot while a Bot may mount multiple channels.
- Remote Web Gateway (`remote_web::RemoteWebGateway`, managed beside `AppState`; see [remote-web-phase1](./design/remote-web-phase1.md)) owns the optional host HTTP/WebSocket control plane, private auth credentials (`remote_web/auth.json`), pairing codes, device sessions, RPC allowlist/boundary guards, static/media asset allowlist, and live `ChatProtocolEvent` and host event fan-out to remote browsers and mobile PWAs.
- Side Ask (`chat::commands::side_ask::SideAskState`, inside `AppState`) owns active cancellation handles for ephemeral right-dock side-question streams without writing back into the main conversation's message persistence.
- Settings persistence owns the full-save permit; platform focus owns the two macOS foreground-return slots. Immutable resources and encapsulated domain handles remain in the composition root.

Callers use narrow operations instead of locking domain maps directly. A state owner must document create, cancel, completion and error cleanup before adding an asynchronous resource. Application-level orchestration still uses `AppState` at command boundaries without reopening mutable domain fields.

## External agents

`RuntimeAgentDef` and `AGENT_DEFS` are the static capability authority. Each definition declares install/update/version behavior, current-config and model-probe strategy, provider-profile strategy, context-window and usage fallback, error recovery, launch/home behavior, sandbox capability, import policy and run policy. Detection supplies runtime availability and dynamic values; top-level orchestration does not infer static behavior from brand-name branches. Binary-only callers without a definition go through an explicit compatibility adapter. Protocol actors continue to communicate with the host through channels and do not acquire `AppHandle`.

MCP form elicitation supports the explicitly validated schema subset documented in `external_agents/ask_user.rs`. Required/optional status and value constraints travel through parser, generated protocol, UI and encoder. Omitted values, explicit empty strings, `0` and `false` remain distinct.

## Storage

[ConversationHost](../crates/kivio-chat-core/src/repository/host.rs) supplies data location, native session retirement and change publication. The repository owns revision checks, the write and index update. A verified body followed by a failed cleanup is a committed mutation. Recover its revision before deciding whether further work is needed.

Conversation files remain the source of truth. The existing repository contract continues to own keyed locks, revision/CAS, migration barriers and index locks. Conversation, index, project, set, assistant, migration and search implementations are private `chat::storage` modules behind the existing facade. Search tolerates a corrupt conversation as a skipped result rather than blocking valid conversations.

Atomic writes keep the established order: write a temporary file, flush it, then atomically replace the destination. Rename-failure tests prove that an old record stays readable and no temporary file is leaked; restart tests create a fresh storage owner and re-read the committed record from disk. Do not introduce another repository or a second write path for the same logical record.

Local sensitive credentials (model OAuth tokens under `provider-oauth/`, IM channel secrets under `im/credentials/`, Remote Web auth under `remote_web/auth.json`) MUST be stored as private JSON files inside `app_data_dir()` with atomic writes and Unix `0700` directory / `0600` file permissions. OS Keychain (`keyring` crate) is strictly forbidden for all new and refactored features (enforced by `npm run architecture:check`; see [engineering standards](./engineering-standards.md#严禁使用系统钥匙串存储凭据)).

## Required checks

Before merging architecture changes, run:

```sh
npm run architecture:check
npm run lint
npm run typecheck
npm run test
cargo test --manifest-path src-tauri/Cargo.toml
```

Ignored live external-CLI tests require installed and authenticated third-party tools. Platform window/capture behavior must be smoke-tested on its actual Windows or macOS target; source inspection is not a substitute for that platform result.
