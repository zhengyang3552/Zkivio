import { takeEditorPreload } from './editorPreload'
import { editorOwner, subscribeEditorOwner } from './navigation'
import { bindEmbeddedHost } from './embeddedHost'
import { startPeerLinkAutoSync } from './peerLinkAutoSync'
import { matchesTarget } from './targetedCommand'
import { convertFileSrc as nativeConvertFileSrc, invoke as nativeInvoke } from '@tauri-apps/api/core'
import { listen as nativeListen, type EventCallback, type EventName, type Options } from '@tauri-apps/api/event'
import { isRemoteSessionTier } from '../api/environmentContracts'
import { bindDesktopIpc, type DesktopIpc } from '../api/environmentIpc'
import {
  createEditorEventRelay,
  generateRpcCommandId,
  invokeEnvironmentRpc,
  isMutatingRpcCommand,
  sidebarChangeScope,
  type BoundHostSession,
  type EditorSessionSource,
} from '../api/remoteBridge'
import {
  environmentCapabilities,
  environmentView,
  requireCurrentView,
  selectEnvironmentView,
  setEnvironmentCapabilities,
} from '../api/environmentView'
import { bindDesktopPreferences } from '../api/clientPreferences'
import { refreshSettingsSnapshot } from '../api/settingsCache'
import { joinBaseUrlPath } from './hostClassification'
import {
  ConnectionBlockedError,
  deriveFallbackSessionTier,
  isConnectionAttemptError,
  supportsHostPhysicalFeatures,
} from './model'
import { getSharedEnvironmentRegistry, type EnvironmentRegistry } from './registry'
import type { EnvironmentRpcSession } from './session'

/** Refresh 30m-bucketed signed asset URLs 5 minutes before expiry so active DOM nodes stay valid. */
export const SIGNED_ASSET_REFRESH_SKEW_MS = 5 * 60_000

interface CachedSignedAsset {
  readonly url: string
  readonly expiresAt: number
}

interface SignedAssetRpcResponse {
  readonly url: string
  readonly relativeUrl?: string
  readonly expiresAt: number
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function toSignPath(path: string, protocol?: string): string {
  if (protocol === 'kivio-preview') {
    return path.startsWith('preview:') || path.startsWith('kivio-preview:')
      ? path
      : `preview:${path}`
  }
  return path
}

class SignedEnvironmentAssetCache {
  private readonly entries = new Map<string, CachedSignedAsset>()
  private readonly inflight = new Map<string, Promise<string>>()

  async sign(
    session: BoundHostSession,
    path: string,
    options?: { readonly protocol?: string; readonly download?: boolean },
  ): Promise<string> {
    const signPath = toSignPath(path, options?.protocol)
    const download = options?.download === true
    const key = (download ? 'dl:' : 'in:') + signPath
    const now = Date.now()
    const cached = this.entries.get(key)
    if (cached && cached.expiresAt > now + SIGNED_ASSET_REFRESH_SKEW_MS) {
      return cached.url
    }
    const pending = this.inflight.get(key)
    if (pending) return pending

    const request = (async () => {
      const signed = (await session.invokeRpc('remote_sign_asset_url', {
        path: signPath,
        ...(download ? { download: true } : {}),
      })) as SignedAssetRpcResponse
      const rel = signed.relativeUrl || signed.url
      const fullUrl =
        rel.startsWith('http://') || rel.startsWith('https://')
          ? rel
          : joinBaseUrlPath(session.httpBaseUrl, rel)
      if (typeof signed.expiresAt === 'number' && Number.isFinite(signed.expiresAt)) {
        this.entries.set(key, { url: fullUrl, expiresAt: signed.expiresAt })
      }
      return fullUrl
    })().finally(() => {
      this.inflight.delete(key)
    })

    this.inflight.set(key, request)
    return request
  }

  peekOrPrefetch(
    session: BoundHostSession,
    path: string,
    protocol?: string,
  ): string | null {
    const signPath = toSignPath(path, protocol)
    const key = 'in:' + signPath
    const now = Date.now()
    const cached = this.entries.get(key)
    if (cached && cached.expiresAt > now + SIGNED_ASSET_REFRESH_SKEW_MS) {
      return cached.url
    }
    // Timeline pages request a signature on mount. Do not block text on a
    // whole window of pages or mount an iframe with an unsigned fallback.
    if (protocol === 'kivio-preview' && path.startsWith('render/')) return null
    void this.sign(session, path, { protocol }).catch(() => {})
    if (cached && cached.expiresAt > now) {
      return cached.url
    }
    if (protocol === 'kivio-preview') {
      return `${joinBaseUrlPath(session.httpBaseUrl, '/api/v1/preview')}?path=${encodeURIComponent(path)}`
    }
    return `${joinBaseUrlPath(session.httpBaseUrl, '/api/v1/asset')}?path=${encodeURIComponent(path)}`
  }

  async prewarmForRpc(
    cmd: string,
    _args: Record<string, unknown>,
    result: unknown,
    session: BoundHostSession,
  ): Promise<void> {
    if (cmd === 'create_html_preview' && typeof result === 'string' && result.trim()) {
      await this.sign(session, result, { protocol: 'kivio-preview' }).catch(() => {})
      return
    }
    if (cmd === 'mcp_app_load_resource' && isRecord(result) && typeof result.previewId === 'string') {
      await this.sign(session, result.previewId, { protocol: 'kivio-preview' }).catch(() => {})
      return
    }
    if (cmd === 'bots_open_page_preview' && isRecord(result) && typeof result.id === 'string') {
      await this.sign(session, result.id, { protocol: 'kivio-preview' }).catch(() => {})
    }
  }
}

// Signatures are bound to the connection which requested them. Reusing an
// environment ID after logout must never reuse the old account's signed URLs.
let wrappers = new WeakMap<EnvironmentRpcSession, BoundHostSession>()
let caches = new WeakMap<BoundHostSession, SignedEnvironmentAssetCache>()

function assetCache(session: BoundHostSession): SignedEnvironmentAssetCache {
  let cache = caches.get(session)
  if (!cache) {
    cache = new SignedEnvironmentAssetCache()
    caches.set(session, cache)
  }
  return cache
}

export function resetSignedEnvironmentAssetCacheForTest(): void {
  caches = new WeakMap()
  wrappers = new WeakMap()
}

function wrapRpcSession(
  registry: EnvironmentRegistry,
  environmentId: string,
  session: EnvironmentRpcSession,
): BoundHostSession | null {
  if (!matchesTarget(environmentId, session)) return null
  const existing = wrappers.get(session)
  if (existing) return existing
  // Only reuse a complete response from this authenticated session on
  // re-entry. A live, unchanged projects array is an invalidation token,
  // never the source of workspace permissions or project settings.
  let projects: { version: object; view: object; expires: number; result: unknown } | undefined
  const projectVersion = () => {
    const shell = registry.getShellController(environmentId)?.getState()
    return shell?.status === 'live' ? shell.snapshot?.projects : undefined
  }
  let projectRead = 0
  const hostPhysicalTools = supportsHostPhysicalFeatures(
    session.prepared.target,
    session.prepared.descriptor,
  )
  const bound: BoundHostSession = {
    environmentId,
    httpBaseUrl: session.prepared.httpBaseUrl,
    serverVersion: session.prepared.descriptor?.serverVersion,
    get sessionTier() {
      return session.getSessionTier?.() ?? deriveFallbackSessionTier(session.prepared.httpAuthorization)
    },
    hostPhysicalTools,
    async invokeRpc(cmd, args, options) {
      const list = cmd === 'chat_get_projects' && !options?.commandId && !Object.keys(args).length
      const view = environmentView()
      const version = list && projectVersion()
      if (options?.commandId) {
        projects = undefined
        projectRead++
      }
      const preload = !options?.commandId && takeEditorPreload(registry, session, cmd, args)
      if (!preload && version && projects?.version === version && projects.view !== view && projects.expires > Date.now()) {
        projects.view = view
        return projects.result
      }
      const ticket = list ? ++projectRead : 0
      if (list) projects = undefined
      let result: unknown
      if (preload) {
        result = await preload
        if (options?.signal?.aborted || editorOwner(registry) !== environmentId ||
          registry.getSupervisor(environmentId)?.getSession() !== session) {
          throw new DOMException('Editor changed', 'AbortError')
        }
      }
      result ??= await session.invokeRpc(cmd, args, options)
      if (version && ticket === projectRead && view === environmentView() && !options?.signal?.aborted
        && projectVersion() === version && isRecord(result) && result.success && Array.isArray(result.projects)) {
        projects = { version, view, result, expires: Date.now() + 30_000 }
      }
      return result
    },
    sendFrame: (frame) => session.sendFrame(frame),
    subscribeFrames(listener) {
      // Both bridges refresh their lists via RPC. A recovery snapshot or HTTP
      // fallback can replace both lists without another live shell_event.
      const shell = registry.getShellController(environmentId)
      let live = shell?.getState().status === 'live'
      const stopShell = shell?.subscribe(state => {
        const wasLive = live
        live = state.status === 'live'
        if (!live || wasLive || state.commandHistory?.synchronizedSession !== session ||
            registry.getSupervisor(environmentId)?.getSession() !== session) return
        listener({ type: 'tauri_event', event: 'chat-conversations-changed', payload: null })
        listener({ type: 'tauri_event', event: 'bots-changed', payload: null })
      })
      const stopFrames = session.subscribeFrames(frame => {
        if (isRecord(frame) && (frame.type !== 'shell_event' || !shell || live)) listener(frame)
      })
      return () => {
        stopFrames()
        stopShell?.()
      }
    },
  }
  wrappers.set(session, bound)
  return bound
}

/**
 * Resolves a 30-minute bucketed HMAC-SHA256 signed asset URL against the editor’s remote host.
 * Returns `null` when the editor’s host is the embedded local Tauri backend with no remote session.
 */
export async function resolveSignedEnvironmentAssetUrl(
  path: string,
  options?: {
    readonly protocol?: string
    readonly download?: boolean
    readonly registry?: EnvironmentRegistry
  },
): Promise<string | null> {
  const registry = options?.registry ?? getSharedEnvironmentRegistry()
  const activeId = editorOwner(registry)
  if (registry.isEmbeddedPrimaryLocal(activeId)) return null
  const session = registry.getSupervisor(activeId)?.getSession()
  if (!session) return null
  const bound = wrapRpcSession(registry, activeId, session)
  if (!bound) return null
  const target = environmentView()
  const url = await assetCache(bound).sign(bound, path, {
    protocol: options?.protocol,
    download: options?.download,
  })
  if (target !== environmentView() || editorOwner(registry) !== activeId) return null
  return registry.getSupervisor(activeId)?.getSession() === session ? url : null
}

/**
 * Editor-only channel. Route changes never change the catalog or the primary IPC client.
 */
export function createRegistrySessionSource(
  registry: EnvironmentRegistry = getSharedEnvironmentRegistry(),
): EditorSessionSource {
  const listeners = new Set<() => void>()
  let watchedSupervisor: ReturnType<EnvironmentRegistry['getSupervisor']>
  let watchedEnvId: string | null = null
  let unsubRegistry: (() => void) | null = null
  let unsubSupervisorSession: (() => void) | null = null
  let unsubSupervisorState: (() => void) | null = null

  function emitChange() {
    for (const listener of [...listeners]) {
      listener()
    }
  }

  function syncSupervisorSubscription() {
    const activeId = editorOwner(registry)
    const sup = registry.getSupervisor(activeId)
    if (watchedEnvId === activeId && watchedSupervisor === sup && (!sup || unsubSupervisorSession)) return
    const replaced = watchedEnvId === activeId && watchedSupervisor !== sup
    watchedSupervisor = sup
    const envSwitched = watchedEnvId !== null && watchedEnvId !== activeId
    watchedEnvId = activeId
    unsubSupervisorSession?.()
    unsubSupervisorSession = null
    unsubSupervisorState?.()
    unsubSupervisorState = null
    if (sup && listeners.size) {
      unsubSupervisorSession = sup.subscribeSession(() => {
        emitChange()
      })
      unsubSupervisorState = sup.subscribeState(() => {
        emitChange()
      })
    }
    if (envSwitched || replaced) {
      emitChange()
      void refreshSettingsSnapshot().catch(() => {})
    }
  }

  function getEditorSession(): BoundHostSession | null {
    syncSupervisorSubscription()
    const activeId = editorOwner(registry)
    if (registry.isEmbeddedPrimaryLocal(activeId)) return null
    const raw = registry.getSupervisor(activeId)?.getSession() ?? null
    if (!raw) return null
    return wrapRpcSession(registry, activeId, raw)
  }

  return {
    getEditorOwner: () => editorOwner(registry),
    getEditorSession,
    waitForEditorSession(signal: AbortSignal): Promise<BoundHostSession> {
      const targetId = editorOwner(registry)
      const immediate = getEditorSession()
      if (immediate) return Promise.resolve(immediate)
      if (signal.aborted) {
        return Promise.reject(new DOMException('Aborted', 'AbortError'))
      }
      return new Promise<BoundHostSession>((resolve, reject) => {
        let settled = false
        const cleanup = () => {
          signal.removeEventListener('abort', onAbort)
          unsub()
        }
        const onAbort = () => {
          if (settled) return
          settled = true
          cleanup()
          reject(new DOMException('Aborted', 'AbortError'))
        }
        const check = () => {
          if (settled) return
          if (targetId !== editorOwner(registry)) {
            settled = true
            cleanup()
            reject(new DOMException('已离开原页面，未发送此次请求。', 'AbortError'))
            return
          }
          const session = getEditorSession()
          if (session) {
            settled = true
            cleanup()
            resolve(session)
            return
          }
          const activeId = editorOwner(registry)
          const supervisor = registry.getSupervisor(activeId)
          const bound = supervisor?.getSession()
          if (bound && !matchesTarget(targetId, bound)) {
            settled = true
            cleanup()
            reject(new Error('设备身份不匹配，已取消请求。'))
            return
          }
          const state = supervisor?.getState()
          if (
            state?.phase === 'blocked' &&
            state.lastFailure &&
            isConnectionAttemptError(state.lastFailure) &&
            state.lastFailure instanceof ConnectionBlockedError
          ) {
            settled = true
            cleanup()
            reject(state.lastFailure)
          }
        }
        const unsub = this.subscribeEditorSession(check)
        signal.addEventListener('abort', onAbort, { once: true })
        check()
      })
    },
    subscribeEditorSession(listener: () => void): () => void {
      listeners.add(listener)
      if (!unsubRegistry) {
        const offCatalog = registry.subscribe(syncSupervisorSubscription)
        const offRoute = subscribeEditorOwner(registry, syncSupervisorSubscription)
        unsubRegistry = () => { offCatalog(); offRoute() }
        syncSupervisorSubscription()
      }
      return () => {
        listeners.delete(listener)
        if (!listeners.size) {
          unsubRegistry?.()
          unsubRegistry = null
          unsubSupervisorSession?.()
          unsubSupervisorSession = null
          unsubSupervisorState?.()
          unsubSupervisorState = null
          watchedEnvId = null
          watchedSupervisor = undefined
        }
      }
    },
    resolveAssetUrl(path: string, protocol?: string): string | null {
      const session = getEditorSession()
      if (!session) return null
      return assetCache(session).peekOrPrefetch(session, path, protocol)
    },
    prewarmRpcAssets(cmd, args, result, session) {
      return assetCache(session).prewarmForRpc(cmd, args, result, session)
    },
  }
}

// ---- Desktop Multi-Environment Tauri Bridge ----

// Local administration and the primary device resource sample stay on the primary host.
const PRIMARY_HOST_COMMANDS = new Set([
  'host_resources_snapshot',
  'kivio_link_host_snapshot',
  'kivio_link_host_update',
  'kivio_link_approve_device',
  'kivio_link_revoke_device',
  'remote_web_snapshot',
  'remote_web_update_config',
  'remote_web_create_pairing',
  'remote_web_revoke_session',
  'remote_web_reset_master_token',
])

const DESKTOP_LOCAL_ONLY_EXACT = new Set([
  'get_permission_status',
  'open_permission_settings',
  'remote_web_copy_master_token',
  'kivio_client_store_read',
  'kivio_client_store_write',
  'kivio_primary_local_info',
  'kivio_primary_local_proof',
  'kivio_ssh_environments_list',
  'kivio_ssh_environment_connect',
  'kivio_ssh_environment_disconnect',
  'kivio_preview_tunnels_list',
  'kivio_preview_tunnel_open',
  'kivio_preview_tunnel_close',
  'kivio_tailscale_status',
  'kivio_tailscale_serve_set',
  'kivio_discover_nearby_devices',
  'kivio_pinned_tls_connect',
  'kivio_pinned_tls_disconnect',
  'open_external',
  'open_html_preview',
  'start_dragging',
  'chat_write_clipboard_text',
  'chat_remember_last_route',
  'chat_report_notification_view',
  'chat_traffic_light_center_y',
  'chat_list_conversation_popouts',
  'chat_open_conversation_popout',
  'chat_close_conversation_popout',
  'chat_focus_conversation_popout',
  'chat_take_external_sends',
  'chat_ack_external_send',
  'chat_renew_external_sends',
  'chat_release_external_sends',
  'dock_available_editors',
  'dock_workspace_watch_set',
])

const DESKTOP_LOCAL_ONLY_PREFIXES = [
  'plugin:window|',
  'plugin:webview|',
  'plugin:app|',
  'plugin:opener|',
  'plugin:shell|',
  'plugin:clipboard-manager|',
  'plugin:global-shortcut|',
  'plugin:process|',
  'plugin:updater|',
  'plugin:os|',
  'plugin:fs|',
  'plugin:notification|',
  'chat_window_',
  'translate_',
  'resolve_translation_',
  'lens_',
  'permissions_',
  'hotkey_',
]

const DESKTOP_ALWAYS_LOCAL_EVENTS = new Set([
  // Each remote notification feed owns its own subscription, even off screen.
  'device-notifications-changed',
  'kivio-link-changed',
  'kivio-link-host-changed',
  'remote-web-changed',
  'app-update-changed',
  'chat-open-request',
  'chat-popout-scope-changed',
  'chat-popouts-changed',
])

function isDesktopLocalOnlyCommand(cmd: string): boolean {
  if (DESKTOP_LOCAL_ONLY_EXACT.has(cmd)) return true
  return DESKTOP_LOCAL_ONLY_PREFIXES.some((prefix) => cmd.startsWith(prefix))
}

function isDesktopAlwaysLocalEvent(event: string): boolean {
  return event.startsWith('tauri://') || DESKTOP_ALWAYS_LOCAL_EVENTS.has(event)
}

let installed = false

/** Route window IPC to the local host and entity IPC to its bound editor. */
export function installDesktopMultiEnvironmentBridge(
  registry: EnvironmentRegistry = getSharedEnvironmentRegistry(),
): () => void {
  if (installed || typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return () => {}
  const unbindEmbedded = bindEmbeddedHost(registry, nativeInvoke)
  const primaryId = registry.getSnapshot().primaryLocalEnvironmentId
  const unbindPreferences = primaryId && bindDesktopPreferences(
    () => registry.readEnvironmentSettings(primaryId),
    (settings, version) => registry.saveEnvironmentSettings(primaryId, settings, version),
  )
  const sessionSource = createRegistrySessionSource(registry)
  const lifetime = new AbortController()
  const eventSubscribers = new Map<string, Map<number, EventCallback<unknown>>>()
  const eventRelay = createEditorEventRelay(eventSubscribers)
  // Native listener IDs are private to Tauri's unlisten closure.
  let nextSyntheticId = -1
  const remoteChannels = new Map<string | null, (payload: unknown) => void>()
  let attachedSession: BoundHostSession | null = null
  let lastEditorOwner: string | null = null
  let unsubFrames: (() => void) | null = null

  function dispatchSyntheticEvent(event: string, payload: unknown) {
    for (const [id, handler] of eventSubscribers.get(event) ?? []) {
      try {
        handler({ event, id, payload })
      } catch (err) {
        queueMicrotask(() => { throw err })
      }
    }
  }

  function syncEditorSession() {
    const snap = registry.getSnapshot()
    const currentEnvId = editorOwner(registry)
    const isLocal = registry.isEmbeddedPrimaryLocal(currentEnvId)
    const primaryLocal = snap.primaryLocalEnvironmentId === currentEnvId
    const nextSession = isLocal ? null : sessionSource.getEditorSession()
    const sameNonEmbeddedEnv = !isLocal
      && environmentView().environmentId === currentEnvId
      && environmentView().primaryLocal === primaryLocal
    const nextCapabilities = isLocal
      ? { sessionTier: 'local_admin' as const, hostPhysicalTools: true }
      : {
          sessionTier: nextSession?.sessionTier
            ?? (sameNonEmbeddedEnv
              ? environmentCapabilities().sessionTier
              : primaryLocal ? 'local_admin' as const : 'owner_full_device' as const),
          hostPhysicalTools: nextSession?.hostPhysicalTools
            ?? (sameNonEmbeddedEnv ? environmentCapabilities().hostPhysicalTools : false),
        }
    selectEnvironmentView(currentEnvId, primaryLocal, isLocal ? registry : nextSession, nextCapabilities)

    const envChanged = lastEditorOwner !== null && lastEditorOwner !== currentEnvId
    const sessionReady = lastEditorOwner !== null && nextSession !== null && nextSession !== attachedSession
    lastEditorOwner = currentEnvId

    if (nextSession !== attachedSession) {
      unsubFrames?.()
      unsubFrames = null
      attachedSession = nextSession
      eventRelay.attach(nextSession)
      if (nextSession) {
        const target = environmentView()
        unsubFrames = nextSession.subscribeFrames((frame) => {
          if (target !== environmentView() || nextSession !== attachedSession || registry.isEmbeddedPrimaryLocal(editorOwner(registry)) || lifetime.signal.aborted) return
          switch (frame.type) {
            case 'hello':
              if (isRemoteSessionTier(frame.sessionTier)) {
                setEnvironmentCapabilities({
                  sessionTier: frame.sessionTier,
                  hostPhysicalTools: nextSession.hostPhysicalTools ?? false,
                })
              }
              break
            case 'tauri_event':
              if (typeof frame.event === 'string' && !isDesktopAlwaysLocalEvent(frame.event)) {
                dispatchSyntheticEvent(frame.event, frame.payload)
              }
              break
            case 'chat_protocol': {
              const ev = isRecord(frame.event) ? frame.event : {}
              const cid = ev.conversationId
              for (const [conversationId, receive] of remoteChannels) {
                if (!conversationId || cid === conversationId) receive(frame.event)
              }
              break
            }
            case 'shell_event': {
              const ev = isRecord(frame.event) ? frame.event : {}
              if (ev.aggregateKind === 'bot') {
                dispatchSyntheticEvent('bots-changed', null)
              } else {
                dispatchSyntheticEvent('chat-conversations-changed', sidebarChangeScope(ev))
              }
              break
            }
          }
        })
      }
    }

    if (envChanged && !isLocal) {
      void nativeInvoke('chat_report_notification_view', { route: '', viewing: false }).catch(() => {})
    }

    if (envChanged || sessionReady) {
      remoteChannels.clear()
      dispatchSyntheticEvent('chat-protocol-channel-reset', null)
      dispatchSyntheticEvent('chat-conversations-changed', null)
      dispatchSyntheticEvent('bots-changed', null)
    }
  }

  const unsubSource = sessionSource.subscribeEditorSession(syncEditorSession)
  const unsubRegistry = registry.subscribe(syncEditorSession)
  syncEditorSession()

  async function listen<T>(event: EventName, handler: EventCallback<T>, options?: Options) {
    if (isDesktopAlwaysLocalEvent(event)) return nativeListen(event, handler, options)
    const native = nativeListen<T>(event, message => {
      if (lifetime.signal.aborted) return
      if (registry.isEmbeddedPrimaryLocal(editorOwner(registry))) handler(message)
      else if (event === 'kivio-settings-changed' && primaryId && registry.isEmbeddedPrimaryLocal(primaryId)) {
        // The primary window's appearance may change while a remote item is open.
        void refreshSettingsSnapshot().catch(() => {})
      }
    }, options)
    let stop: (() => void) | undefined
    const id = nextSyntheticId--
    const subscribers = eventSubscribers.get(event) ?? new Map<number, EventCallback<unknown>>()
    subscribers.set(id, handler as EventCallback<unknown>)
    eventSubscribers.set(event, subscribers)
    eventRelay.listen(event)
    const unlisten = () => {
      if (!subscribers.delete(id)) return
      lifetime.signal.removeEventListener('abort', unlisten)
      if (!subscribers.size) {
        eventSubscribers.delete(event)
        eventRelay.remove(event)
      }
      stop?.()
    }
    lifetime.signal.addEventListener('abort', unlisten, { once: true })
    try {
      stop = await native
    } catch (error) {
      unlisten()
      throw error
    }
    if (lifetime.signal.aborted) stop()
    return unlisten
  }

  const invoke: DesktopIpc['invoke'] = async (cmd, rawArgs, options, owner, pinnedOwner) => {
    const args = isRecord(rawArgs) ? rawArgs : {}

    if (cmd === 'chat_report_notification_view') {
      if (!registry.isEmbeddedPrimaryLocal(editorOwner(registry))) {
        return nativeInvoke(cmd, { route: '', viewing: false }, options)
      }
      return nativeInvoke(cmd, rawArgs, options)
    }
    if (isDesktopLocalOnlyCommand(cmd)) return nativeInvoke(cmd, rawArgs, options)

    if (pinnedOwner && owner && !PRIMARY_HOST_COMMANDS.has(cmd)) {
      if (owner.primaryLocal || !owner.environmentId || registry.isEmbeddedPrimaryLocal(owner.environmentId)) {
        const primary = owner.environmentId || registry.getSnapshot().primaryLocalEnvironmentId
        if (!primary || registry.isEmbeddedPrimaryLocal(primary)) {
          return nativeInvoke(cmd, rawArgs, options)
        }
        const local = registry.getSupervisor(primary)?.getSession()
        if (!local || !matchesTarget(primary, local)) {
          throw new Error('本机后台服务尚未连接，请稍后重试。')
        }
        return local.invokeRpc(cmd, args, {
          ...(isMutatingRpcCommand(cmd, args) ? { commandId: generateRpcCommandId() } : {}),
          signal: lifetime.signal,
        })
      }
      const entry = registry.getSnapshot().entries.find((item) => item.target.environmentId === owner.environmentId)
      if (!entry?.enabled || registry.getSnapshot().states[owner.environmentId]?.phase === 'blocked') {
        throw new Error('目标设备不可用，请重新连接。')
      }
      const remoteSession = registry.getSupervisor(owner.environmentId)?.getSession()
      const bound = remoteSession ? wrapRpcSession(registry, owner.environmentId, remoteSession) : null
      if (!bound) {
        throw new Error('目标设备已离线或连接已更换。')
      }
      const commandId = isMutatingRpcCommand(cmd, args) ? generateRpcCommandId() : undefined
      const result = await bound.invokeRpc(cmd, args, {
        ...(commandId ? { commandId } : {}),
        signal: lifetime.signal,
      })
      await assetCache(bound).prewarmForRpc(cmd, args, result, bound)
      return result
    }

    // Window operations have no entity owner. Never inherit the open chat's device.
    if (!owner || PRIMARY_HOST_COMMANDS.has(cmd)) {
      const primary = registry.getSnapshot().primaryLocalEnvironmentId
      if (primary && registry.isEmbeddedPrimaryLocal(primary)) return nativeInvoke(cmd, rawArgs, options)
      const local = primary && registry.getSupervisor(primary)?.getSession()
      if (!primary || !local || !matchesTarget(primary, local)) {
        throw new Error('本机后台服务尚未连接，请稍后重试。')
      }
      return local.invokeRpc(cmd, args, {
        ...(isMutatingRpcCommand(cmd, args) ? { commandId: generateRpcCommandId() } : {}),
        signal: lifetime.signal,
      })
    }

    const target = owner
    requireCurrentView(target, editorOwner(registry))
    if (registry.isEmbeddedPrimaryLocal(target.environmentId)) {
      try {
        const result = await nativeInvoke(cmd, rawArgs, options)
        requireCurrentView(target)
        return result
      } catch (error) {
        requireCurrentView(target)
        throw error
      }
    }

    if (cmd === 'open_html_render') {
      if (typeof args.conversationId === 'string' && typeof args.attachmentId === 'string') {
        const activeSess =
          sessionSource.getEditorSession() ??
          (await sessionSource.waitForEditorSession(lifetime.signal))
        requireCurrentView(target, activeSess.environmentId)
        const url = await assetCache(activeSess).sign(
          activeSess,
          `render/${args.conversationId}/${args.attachmentId}`,
          { protocol: 'kivio-preview' },
        )
        requireCurrentView(target)
        if (sessionSource.getEditorSession() !== activeSess) throw new DOMException('连接已更换。', 'AbortError')
        return nativeInvoke('open_external', { url })
      }
      return null
    }

    return invokeEnvironmentRpc(sessionSource, cmd, args, lifetime.signal, target)
  }

  function convertFileSrc(filePath: string, protocol?: string): string {
    if (registry.isEmbeddedPrimaryLocal(editorOwner(registry))) {
      return nativeConvertFileSrc(filePath, protocol)
    }
    return sessionSource.resolveAssetUrl(filePath, protocol) ?? ''
  }

  const unbindIpc = bindDesktopIpc({
    invoke, listen, convertFileSrc,
    isEmbedded: () => registry.isEmbeddedPrimaryLocal(editorOwner(registry)),
    subscribeRemoteChat: (id, receive) => { remoteChannels.set(id, receive) },
  })
  const stopPeerAutoSync = startPeerLinkAutoSync(registry)
  installed = true
  return () => {
    if (lifetime.signal.aborted) return
    lifetime.abort()
    stopPeerAutoSync()
    eventRelay.attach(null)
    unsubFrames?.()
    unsubSource()
    unsubRegistry()
    if (unbindPreferences) unbindPreferences()
    unbindEmbedded()
    unbindIpc()
    remoteChannels.clear()
    setEnvironmentCapabilities({ sessionTier: 'local_admin', hostPhysicalTools: true })
    installed = false
  }
}
