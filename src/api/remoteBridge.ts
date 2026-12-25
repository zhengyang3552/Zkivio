import { SERIALIZE_TO_IPC_FN } from '@tauri-apps/api/core'
import {
  extractRemotePolicyError,
  formatRemotePolicyError,
  isRemoteSessionTier,
  parseRemotePolicyError,
  readRpcResult,
  RemoteHttpError,
  UnconfirmedCommandError,
  type RemoteCommandTier,
  type RemotePolicyErrorCode,
  type RemotePolicyErrorInfo,
  type RemoteSessionTier,
} from './environmentContracts'
import { copyToClipboard } from '../utils/clipboard'
import {
  environmentCapabilities,
  environmentView,
  requireCurrentView,
  selectEnvironmentView,
  setEnvironmentCapabilities,
  subscribeEnvironmentView,
} from './environmentView'

export {
  extractRemotePolicyError,
  formatRemotePolicyError,
  parseRemotePolicyError,
  RemoteHttpError,
  type RemoteCommandTier,
  type RemotePolicyErrorCode,
  type RemotePolicyErrorInfo,
  type RemoteSessionTier,
}

const API = '/api/v1'
const RESET_EVENT = 'chat-protocol-channel-reset'
const EMPTY_ARGS = {}
const METADATA = {
  currentWindow: { label: 'chat' },
  currentWebview: { label: 'chat', windowLabel: 'chat' },
}

// A partial shell row cannot replace the authoritative sidebar row. These
// events need that list only. Pins use conversation.patched, and recovery,
// group changes and unknown events deliberately keep the full refresh.
const rowChanges = new Set([
  'conversation.run_started', 'conversation.run_completed', 'conversation.run_failed', 'conversation.run_cancelled',
  'conversation.approval_requested', 'conversation.consent_requested', 'conversation.input_requested',
  'conversation.interaction_resolved', 'conversation.unread_updated',
  'conversation.subagent_updated', 'conversation.subagent_activity', 'conversation.title_updated',
  'conversation.goal_updated', 'conversation.plan_updated', 'conversation.todo_updated', 'conversation.updated',
])
export function sidebarChangeScope(event: Record<string, unknown>): 'rows' | null {
  return event.aggregateKind === 'conversation' && typeof event.eventType === 'string' &&
    rowChanges.has(event.eventType) ? 'rows' : null
}

export type RemoteConnectionStatus = 'connecting' | 'connected' | 'reconnecting'

let appVersion = 'remote'

export function isRemoteWebDocument(): boolean {
  return typeof window !== 'undefined'
    && !('__TAURI_INTERNALS__' in window)
    && Boolean(document.querySelector('meta[name="kivio-remote-web"]'))
}

/** 当前是否运行在已激活的远程网页浏览器会话中（供组件隐藏纯桌面专属死按钮）。 */
export function isRemoteWebSession(): boolean {
  return typeof document !== 'undefined' && document.documentElement.dataset.remoteWeb === '1'
}

const teardownListeners = new Set<() => void>()

/** Subscribe to remote Tauri bridge teardown or replacement so module-level listeners can reset. */
export function onRemoteBridgeTeardown(listener: () => void): () => void {
  teardownListeners.add(listener)
  return () => { teardownListeners.delete(listener) }
}

function notifyRemoteBridgeTeardown(): void {
  for (const listener of [...teardownListeners]) {
    try {
      listener()
    } catch {
      // One teardown listener failing must not block others.
    }
  }
}

async function remoteRequest(path: string, options: RequestInit = {}): Promise<Response> {
  return fetch(`${API}${path}`, { credentials: 'same-origin', redirect: 'error', ...options })
}

async function responseValue(response: Response): Promise<unknown> {
  if (response.ok) {
    const type = response.headers.get('content-type') ?? ''
    if (type.includes('application/octet-stream')) return response.arrayBuffer()
    if (type.includes('application/json')) return response.json()
    return null
  }
  const data: unknown = await response.json().catch(() => null)
  const policy = response.status === 403 ? parseRemotePolicyError(data) : null
  const detail = data && typeof data === 'object' && 'error' in data ? data.error : undefined
  throw new RemoteHttpError(response.status, detail, policy)
}

function remotePost(path: string, body?: unknown, signal?: AbortSignal): Promise<Response> {
  const headers = new Headers({ 'X-Remote-Client': '1' })
  if (body !== undefined) headers.set('Content-Type', 'application/json')
  return remoteRequest(path, { method: 'POST', headers, body: JSON.stringify(body), signal })
}

export async function checkRemoteSession(signal?: AbortSignal): Promise<boolean> {
  const [health, session] = await Promise.all([
    remoteRequest('/health', { signal }),
    remoteRequest('/auth/me', { signal }),
  ])
  const info = await responseValue(health)
  if (info && typeof info === 'object' && 'version' in info && typeof info.version === 'string') {
    appVersion = info.version
  }
  if (session.status === 401) return false
  await responseValue(session)
  return true
}

export async function loginRemote(credential: string, deviceLabel: string, signal?: AbortSignal): Promise<void> {
  await responseValue(await remotePost('/auth/login', { credential, deviceLabel }, signal))
}

export async function logoutRemote(): Promise<void> {
  const response = await remotePost('/auth/logout')
  if (response.status !== 401) await responseValue(response)
}

export interface BoundHostSession {
  readonly environmentId: string
  readonly httpBaseUrl: string
  readonly serverVersion?: string
  readonly sessionTier?: RemoteSessionTier
  readonly hostPhysicalTools?: boolean
  invokeRpc(
    cmd: string,
    args: Record<string, unknown>,
    options?: { readonly commandId?: string; readonly signal?: AbortSignal },
  ): Promise<unknown>
  sendFrame(frame: Record<string, unknown>): void
  subscribeFrames(listener: (frame: Record<string, unknown>) => void): () => void
}

// Shell streams already drive conversation and bot catalog invalidations for BoundHostSession.
const SHELL_DRIVEN_EDITOR_EVENTS = new Set(['chat-conversations-changed', 'bots-changed'])

// Editor listeners move together. The previous socket may stay open for the sidebar.
export function createEditorEventRelay(listeners: ReadonlyMap<string, unknown>) {
  let session: BoundHostSession | null = null
  const active = new Set<string>()
  function listen(event: string) {
    if (!session || event.startsWith('tauri://') || SHELL_DRIVEN_EDITOR_EVENTS.has(event) || active.has(event)) return
    active.add(event)
    session.sendFrame({ type: 'listen', event })
  }
  return {
    listen,
    attach(next: BoundHostSession | null) {
      if (next === session) return
      for (const event of active) session?.sendFrame({ type: 'unlisten', event })
      active.clear()
      session = next
      if (next) for (const event of listeners.keys()) listen(event)
    },
    remove(event: string) {
      // React may immediately mount the replacement editor in the same commit.
      const owner = session
      queueMicrotask(() => {
        if (session !== owner || listeners.has(event) || !active.delete(event)) return
        session?.sendFrame({ type: 'unlisten', event })
      })
    },
  }
}

export interface EditorSessionSource {
  getEditorOwner(): string
  getEditorSession(): BoundHostSession | null
  waitForEditorSession(signal: AbortSignal): Promise<BoundHostSession>
  subscribeEditorSession(listener: () => void): () => void
  resolveAssetUrl(path: string, protocol?: string): string | null
  prewarmRpcAssets?(
    cmd: string,
    args: Record<string, unknown>,
    result: unknown,
    session: BoundHostSession,
  ): Promise<void>
}

// Multiple components mount together (including when a connection comes
// back). Only join identical reads from the same editor and caller lifetime.
// Drop at settlement or on any command, so explicit refreshes still go live.
const startupReads = new Set([
  'get_settings', 'chat_get_conversation_window', 'chat_get_assistants', 'chat_get_conversation_pins',
  'chat_get_conversations', 'chat_get_sets', 'chat_detect_external_agents', 'chat_skills_list',
  'chat_thinking_capabilities_for_model', 'dock_resolve_cwd', 'dock_capabilities', 'bots_get_snapshot',
])
const bursts = new WeakMap<BoundHostSession, Map<string, {
  signal: AbortSignal; until: number; promise: Promise<unknown>
}>>()

/** Capture the target before waiting for a connection. Neither route upgrades
 * nor opening a different entity may redirect an existing command. */
export async function invokeEnvironmentRpc(
  source: EditorSessionSource,
  cmd: string,
  args: Record<string, unknown>,
  signal: AbortSignal,
  target = environmentView(),
): Promise<unknown> {
  requireCurrentView(target, source.getEditorOwner())
  const commandId = commandIdFor(cmd, args)
  const session = source.getEditorSession() ?? await source.waitForEditorSession(signal)
  requireCurrentView(target, session.environmentId)
  if (signal.aborted) throw new DOMException('Aborted', 'AbortError')
  if (commandId) bursts.delete(session)
  if (!commandId && startupReads.has(cmd)) {
    let reads = bursts.get(session)
    if (!reads) bursts.set(session, reads = new Map())
    const key = JSON.stringify([target.revision, cmd, args])
    const previous = reads.get(key)
    if (previous?.signal === signal && previous.until > performance.now()) return previous.promise
    const promise = dispatch().finally(() => {
      if (reads.get(key)?.promise === promise) reads.delete(key)
    })
    reads.set(key, { signal, until: performance.now() + 64, promise })
    return promise
  }
  return dispatch()

  async function dispatch() {
    // Building a DPoP proof or a local IPC signature can yield before fetch.
    // Invalidate the pending request even on an A → B → A round trip.
    const request = new AbortController()
    const abort = () => request.abort()
    const unsubscribe = subscribeEnvironmentView(abort)
    signal.addEventListener('abort', abort, { once: true })
    try {
      const result = await session.invokeRpc(cmd, args, {
        ...(commandId ? { commandId } : {}),
        signal: request.signal,
      })
      requireCurrentView(target)
      if (source.prewarmRpcAssets) await source.prewarmRpcAssets(cmd, args, result, session)
      requireCurrentView(target)
      return result
    } catch (error) {
      // A late error can itself contain a complete conversation or settings snapshot.
      requireCurrentView(target)
      throw error
    } finally {
      unsubscribe()
      signal.removeEventListener('abort', abort)
    }
  }
}

const READ_ONLY_COMMAND_PREFIXES = [
  'get_',
  'list_',
  'load_',
  'read_',
  'check_',
  'search_',
  'query_',
  'detect_',
  'find_',
  'resolve_',
  'inspect_',
  'peek_',
  'chat_get_',
  'chat_list_',
  'chat_read_',
  'chat_search_',
  'chat_query_',
  'chat_detect_',
  'chat_inspect_',
  'bots_get_',
  'bots_list_',
  'bots_read_',
]

const READ_ONLY_COMMAND_EXACT = new Set([
  'dock_capabilities', 'dock_project_repositories', 'dock_project_preview',
  'dock_terminal_read',
  'dock_fs_list', 'dock_fs_search', 'dock_fs_page', 'dock_fs_read', 'dock_project_icon', 'dock_resolve_cwd',
  'dock_git_status', 'dock_git_snapshot', 'dock_git_diff', 'dock_git_log', 'dock_git_commit_diff',
  'dock_git_branches', 'dock_git_diff_stat', 'dock_git_publish_readiness',
  'dock_pr_list', 'dock_pr_links', 'dock_pr_detail',
  'chat_sync_state',
  'chat_thinking_capabilities_for_model',
  'chat_subagent_snapshot',
  'chat_subagent_waiting',
  'chat_subagent_roles',
  'chat_subagent_transcript',
  'chat_subagent_activity',
  'chat_artifacts_list',
  'chat_external_cli_account',
  'chat_session_skills',
  'chat_skills_list',
  'chat_skills_read',
  'chat_mcp_list_tools',
  'chat_mcp_server_status',
  'chat_mcp_list_tool_defs',
  'chat_imported_history_stale',
  'chat_external_native_session_id',
  'chat_memory_get',
  'chat_workflow_runs',
  'mcp_app_load_resource',
  'bot_groups',
  'bot_group_rooms_list',
  'bot_group_room_page',
  'bot_dm_contacts',
  'bot_dm_receiving_topics',
  'bot_dm_page',
  'bots_open_page_preview',
  'im_snapshot',
  'usage_get_stats',
  'provider_oauth_account',
  'provider_oauth_usage',
  'scheduled_tasks_snapshot',
  'scheduled_task_runs',
  'scheduled_tasks_runs_dashboard',
  'scheduled_task_preview',
  'scheduled_task_webhook_status',
  'automation_list',
  'automation_get',
  'automation_validate',
  'automation_active_run',
  'automation_runs_list',
  'automation_run_get',
  'workspace_board_snapshot',
  'workspace_board_project_git',
  'kb_list_libraries',
  'kb_list_documents',
  'notes_list',
  'notes_search',
  'notes_read',
  'notes_trash_list',
  'notes_folders_list',
  'plugins_list',
  'plugins_list_cached',
  'plugin_packages_list',
  'plugin_marketplaces_list',
  'mobile_catalog',
  'media_station_list',
  'media_station_read',
  'media_station_reference',
  'kivio_command_status',
  'market_snapshot',
  'host_resources_snapshot',
  'device_notifications',
  'device_push_key',
  'device_pending_interactions',
  'device_project_identities',
  'remote_sign_asset_url',
  'remote_web_snapshot',
  'kivio_link_host_snapshot',
  'kivio_primary_local_info',
  'kivio_client_store_read',
  'kivio_ssh_environments_list',
  'kivio_preview_tunnels_list',
  'webdav_load',
  'webdav_list',
  'fetch_models',
  'test_provider_connection',
  'test_web_search',
  'network_proxy_test',
])

export function isMutatingRpcCommand(cmd: string, args?: Record<string, unknown>): boolean {
  // PTY keystrokes and resizes are live stream frames, never replayable commands.
  if (cmd === 'dock_terminal_write' || cmd === 'dock_terminal_resize') return false
  if (READ_ONLY_COMMAND_EXACT.has(cmd)) return false
  if (READ_ONLY_COMMAND_PREFIXES.some((prefix) => cmd.startsWith(prefix))) return false
  if (cmd === 'kivio_peer_handoff') return asRecord(args?.action).action !== 'options'
  if (cmd === 'kivio_peer_settings') {
    const { action } = asRecord(args?.action)
    return action !== 'list' && action !== 'targets'
  }
  return true
}

function commandIdFor(cmd: string, args: Record<string, unknown>) {
  if (cmd === 'chat_send_message' && typeof args.userMessageId === 'string'
    && /^msg_[0-9a-f-]{36}$/i.test(args.userMessageId)) return args.userMessageId.slice(4)
  return isMutatingRpcCommand(cmd, args) ? generateRpcCommandId() : undefined
}

export function generateRpcCommandId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID()
  }
  return `cmd-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`
}

type BridgeOptions = {
  onStatusChange: (status: RemoteConnectionStatus) => void
  onRevoked: () => void
  /** Live editor session source backed by `EnvironmentRegistry` / `EnvironmentSupervisor`. */
  sessionSource?: EditorSessionSource
  /** Optional custom HTTP base URL (e.g. cross-origin Kivio Link tunnel or LAN DPoP host). */
  httpBaseUrl?: string
  /** Optional custom WS base URL (defaults to `httpBaseUrl` converted to `ws:`/`wss:`). */
  wsBaseUrl?: string
  /** Optional request authorizer (e.g. ES256 DPoP headers) replacing same-origin cookie auth. */
  authorizeHeaders?: (url: string, method: string) => Promise<Record<string, string>>
  /** Optional WS URL builder (e.g. `?ticket=...&dpop=...` for ES256 DPoP sessions). */
  buildSocketUrl?: (signal: AbortSignal) => Promise<string>
  /** Optional signed asset URL resolver (`/api/v1/assets/:token/:filename`). */
  resolveAssetUrl?: (path: string, protocol?: string) => string | null
}

type Callback = (value: unknown) => void

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function asRecord(value: unknown): Record<string, unknown> {
  return isRecord(value) ? value : EMPTY_ARGS
}

function channelId(raw: unknown): number | undefined {
  let value = raw
  if (value && typeof value === 'object' && SERIALIZE_TO_IPC_FN in value) {
    const serialize = value[SERIALIZE_TO_IPC_FN]
    if (typeof serialize === 'function') value = serialize.call(value)
  }
  const match = typeof value === 'string' && /^__CHANNEL__:(\d+)$/.exec(value)
  return match ? Number(match[1]) : undefined
}

function browserWindowCommand(cmd: string, args: Record<string, unknown>): unknown {
  switch (cmd) {
    case 'set_title':
      if (typeof args.value === 'string') document.title = args.value
      return null
    case 'title':
      return document.title
    case 'inner_size':
    case 'outer_size':
    case 'webview_size':
      return { width: window.innerWidth, height: window.innerHeight }
    case 'inner_position':
    case 'outer_position':
    case 'webview_position':
      return { x: 0, y: 0 }
    case 'scale_factor':
      return window.devicePixelRatio || 1
    case 'is_focused':
    case 'is_visible':
      return !document.hidden
    case 'is_maximized':
    case 'is_minimized':
    case 'is_fullscreen':
    case 'is_decorated':
      return false
    case 'theme':
      return 'light'
    case 'get_all_windows':
      return ['chat']
    case 'get_all_webviews':
      return [METADATA.currentWebview]
    default:
      return null
  }
}

function previewUrl(path: string) {
  return `${API}/preview?path=${encodeURIComponent(path)}`
}

const MAX_BROWSER_UPLOAD_BYTES = 10 * 1024 * 1024
const IMAGE_COMPRESS_THRESHOLD_BYTES = 1.5 * 1024 * 1024
const IMAGE_COMPRESS_MAX_DIM = 2048
const PASTED_IMAGE_MIME_TYPES = new Set([
  'image/png',
  'image/jpeg',
  'image/jpg',
  'image/gif',
  'image/webp',
  'image/bmp',
  'image/tiff',
  'image/heic',
  'image/heif',
])

function isSupportedPastedImageMime(mimeType: string): boolean {
  return PASTED_IMAGE_MIME_TYPES.has(mimeType.trim().toLowerCase())
}

function fileToBase64(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onerror = () => reject(new Error('Failed to read selected file'))
    reader.onload = () => {
      const result = typeof reader.result === 'string' ? reader.result : ''
      const comma = result.indexOf(',')
      resolve(comma >= 0 ? result.slice(comma + 1) : result)
    }
    reader.readAsDataURL(blob)
  })
}

async function maybeCompressImage(file: File): Promise<{ blob: Blob; name: string; mimeType: string }> {
  const mime = file.type || 'application/octet-stream'
  if (!/^image\/(?:jpeg|png|webp|bmp)$/i.test(mime) || file.size <= IMAGE_COMPRESS_THRESHOLD_BYTES) {
    return { blob: file, name: file.name, mimeType: mime }
  }
  try {
    const url = URL.createObjectURL(file)
    try {
      const img = await new Promise<HTMLImageElement>((resolve, reject) => {
        const el = new Image()
        el.onload = () => resolve(el)
        el.onerror = () => reject(new Error('decode failed'))
        el.src = url
      })
      const scale = Math.min(1, IMAGE_COMPRESS_MAX_DIM / Math.max(img.naturalWidth || 1, img.naturalHeight || 1))
      const width = Math.max(1, Math.round((img.naturalWidth || 1) * scale))
      const height = Math.max(1, Math.round((img.naturalHeight || 1) * scale))
      const canvas = document.createElement('canvas')
      canvas.width = width
      canvas.height = height
      const ctx = canvas.getContext('2d')
      if (!ctx) return { blob: file, name: file.name, mimeType: mime }
      ctx.drawImage(img, 0, 0, width, height)
      const compressed = await new Promise<Blob | null>((resolve) => {
        canvas.toBlob(resolve, 'image/jpeg', 0.85)
      })
      if (compressed && compressed.size < file.size) {
        const nextName = file.name.replace(/\.[^.]+$/, '') + '.jpg'
        return { blob: compressed, name: nextName, mimeType: 'image/jpeg' }
      }
    } finally {
      URL.revokeObjectURL(url)
    }
  } catch {
    // 压缩失败时静默回退原图上传。
  }
  return { blob: file, name: file.name, mimeType: mime }
}

function buildFileAccept(filters: unknown): string | undefined {
  if (!Array.isArray(filters) || filters.length === 0) return undefined
  const exts: string[] = []
  for (const item of filters) {
    if (!isRecord(item) || !Array.isArray(item.extensions)) continue
    for (const ext of item.extensions) {
      if (typeof ext === 'string' && ext.trim() && ext.trim() !== '*') {
        exts.push(ext.startsWith('.') ? ext.trim() : `.${ext.trim()}`)
      }
    }
  }
  return exts.length > 0 ? exts.join(',') : undefined
}

function pickBrowserFiles(multiple: boolean, accept?: string): Promise<File[]> {
  return new Promise((resolve) => {
    const input = document.createElement('input')
    input.type = 'file'
    input.multiple = multiple
    if (accept) input.accept = accept
    input.style.position = 'fixed'
    input.style.left = '-9999px'
    input.style.opacity = '0'
    let settled = false
    let focusTimer: number | undefined
    const finish = (files: File[]) => {
      if (settled) return
      settled = true
      window.clearTimeout(focusTimer)
      window.removeEventListener('focus', onWindowFocus)
      input.remove()
      resolve(files)
    }
    const supportsCancel = 'oncancel' in (input as HTMLInputElement & { oncancel?: unknown })
    const onWindowFocus = () => {
      // 现代浏览器（Safari/Chrome）原生派发 cancel，避免短 focus 定时打断 iCloud/HEIC 转码；
      // 不支持 cancel 时放宽兜底延迟到 2000ms，change 到达时仍立即结束。
      if (supportsCancel) return
      window.clearTimeout(focusTimer)
      focusTimer = window.setTimeout(() => {
        finish(Array.from(input.files ?? []))
      }, 2000)
    }
    input.addEventListener('change', () => finish(Array.from(input.files ?? [])))
    input.addEventListener('cancel', () => finish([]))
    window.addEventListener('focus', onWindowFocus)
    document.body.appendChild(input)
    input.click()
  })
}

export function installRemoteTauriBridge({
  onStatusChange,
  onRevoked,
  sessionSource,
  httpBaseUrl,
  wsBaseUrl,
  authorizeHeaders,
  buildSocketUrl,
  resolveAssetUrl,
}: BridgeOptions): () => void {
  const lifetime = new AbortController()
  const signedAssets = new Map<string, { url: string; expiresAt: number }>()

  function endpointUrl(subPath: string): string {
    const dynamicBase = sessionSource?.getEditorSession()?.httpBaseUrl ?? httpBaseUrl
    if (!dynamicBase) return `${API}${subPath}`
    const parsed = new URL(dynamicBase, window.location.href)
    const base = parsed.pathname.replace(/\/+$/, '')
    parsed.pathname = `${base}${API}${subPath}`
    parsed.search = ''
    parsed.hash = ''
    return parsed.toString()
  }

  async function bridgePost(
    subPath: string,
    body?: unknown,
    signal?: AbortSignal,
    commandId?: string,
  ): Promise<Response> {
    if (!httpBaseUrl && !authorizeHeaders && !commandId) {
      return remotePost(subPath, body, signal)
    }
    const url = endpointUrl(subPath)
    const headers = new Headers({ 'X-Remote-Client': '1' })
    if (body !== undefined) headers.set('Content-Type', 'application/json')
    if (commandId) headers.set('X-Kivio-Command-Id', commandId)
    if (authorizeHeaders) {
      const extra = await authorizeHeaders(url, 'POST')
      for (const [k, v] of Object.entries(extra)) headers.set(k, v)
    }
    return fetch(url, {
      method: 'POST',
      headers,
      ...(authorizeHeaders ? {} : { credentials: 'same-origin' }),
      body: body !== undefined ? JSON.stringify(body) : undefined,
      signal,
    })
  }
  const callbacks = new Map<number, { callback: Callback; once: boolean }>()
  const listeners = new Map<string, Set<number>>()
  const eventRelay = createEditorEventRelay(listeners)
  let callbackId = 0
  const channels = new Map<number, { id: number; index: number; conversationId: string | null }>()
  let socket: WebSocket | undefined
  let connectStartedAt = 0
  let reconnect: number | undefined
  let heartbeat: number | undefined
  let probeTimer: number | undefined
  let retry = 1000
  let hasConnected = false
  let disposed = false
  let connecting = false
  const bridgeGlobals: { internals?: unknown; eventInternals?: unknown } = {}

  function unregisterCallback(id: number) {
    callbacks.delete(id)
    channels.delete(id)
  }

  function runCallback(id: number, payload: unknown) {
    const entry = callbacks.get(id)
    if (!entry) return
    if (entry.once) unregisterCallback(id)
    try {
      entry.callback(payload)
    } catch (error) {
      queueMicrotask(() => { throw error })
    }
  }

  function dispatch(event: string, payload: unknown) {
    for (const id of listeners.get(event) ?? []) runCallback(id, { event, id, payload })
  }

  function send(frame: Record<string, unknown>) {
    if (sessionSource) {
      sessionSource.getEditorSession()?.sendFrame(frame)
      return
    }
    if (socket?.readyState === WebSocket.OPEN) socket.send(JSON.stringify(frame))
  }

  let unsubSessionSource: (() => void) | undefined
  let unsubSessionFrames: (() => void) | undefined
  let attachedSession: BoundHostSession | null = null
  let viewedConversationId: string | null = null
  let viewLeaseTimer: number | undefined

  function parseViewedConversationRoute(route: unknown, viewing: unknown): string | null {
    if (viewing !== true || typeof route !== 'string') return null
    const path = route.replace(/^#/, '').split('?')[0] ?? ''
    if (!path.startsWith('chat/')) return null
    try {
      const id = decodeURIComponent(path.slice('chat/'.length)).trim()
      return /^conv_[A-Za-z0-9_-]+$/.test(id) && id.length <= 256 ? id : null
    } catch {
      return null
    }
  }

  function syncSocketViewLease(nextCid: string | null, forceSend = false) {
    if (sessionSource) return
    const changed = viewedConversationId !== nextCid
    viewedConversationId = nextCid
    if (viewLeaseTimer !== undefined) {
      window.clearInterval(viewLeaseTimer)
      viewLeaseTimer = undefined
    }
    if (changed || forceSend) {
      send({
        type: 'report_view',
        conversationId: nextCid,
        viewing: Boolean(nextCid),
      })
    }
    if (nextCid) {
      viewLeaseTimer = window.setInterval(() => {
        if (disposed || viewedConversationId !== nextCid) return
        send({
          type: 'report_view',
          conversationId: nextCid,
          viewing: true,
        })
      }, 45_000)
    }
  }

  function handleInboundFrame(frame: Record<string, unknown>) {
    switch (frame.type) {
      case 'hello':
        if (isRemoteSessionTier(frame.sessionTier)) {
          setEnvironmentCapabilities({
            sessionTier: frame.sessionTier,
            hostPhysicalTools: attachedSession?.hostPhysicalTools ?? false,
          })
        }
        break
      case 'tauri_event':
        if (typeof frame.event === 'string') dispatch(frame.event, frame.payload)
        break
      case 'chat_protocol': {
        const eventConversationId = asRecord(frame.event).conversationId
        for (const channel of Array.from(channels.values())) {
          if (!callbacks.has(channel.id)) {
            channels.delete(channel.id)
            continue
          }
          if (!channel.conversationId || eventConversationId === channel.conversationId) {
            runCallback(channel.id, { index: channel.index++, message: frame.event })
          }
        }
        break
      }
      case 'shell_event': {
        const ev = asRecord(frame.event)
        const aggKind = typeof ev.aggregateKind === 'string' ? ev.aggregateKind : ''
        if (aggKind === 'bot') {
          dispatch('bots-changed', null)
        } else {
          dispatch('chat-conversations-changed', sidebarChangeScope(ev))
        }
        break
      }
      case 'session_revoked':
        revoke()
        break
    }
  }

  function syncBoundSession() {
    if (!sessionSource || disposed || lifetime.signal.aborted) return
    const owner = sessionSource.getEditorOwner()
    const next = sessionSource.getEditorSession()
    const sameRemoteEnv = environmentView().environmentId === owner && !environmentView().primaryLocal
    selectEnvironmentView(owner, false, next, {
      sessionTier: next?.sessionTier ?? (sameRemoteEnv ? environmentCapabilities().sessionTier : 'session_basic'),
      hostPhysicalTools: next?.hostPhysicalTools ?? false,
    })
    if (next === attachedSession) return
    unsubSessionFrames?.()
    unsubSessionFrames = undefined
    attachedSession = next
    eventRelay.attach(next)
    if (!next) {
      onStatusChange(hasConnected ? 'reconnecting' : 'connecting')
      return
    }
    if (next.serverVersion) appVersion = next.serverVersion
    onStatusChange('connected')
    const target = environmentView()
    unsubSessionFrames = next.subscribeFrames(frame => {
      if (target === environmentView() && attachedSession === next && !disposed) handleInboundFrame(frame)
    })
    if (hasConnected) {
      for (const id of Array.from(channels.keys())) unregisterCallback(id)
      dispatch(RESET_EVENT, null)
      dispatch('chat-conversations-changed', null)
      dispatch('bots-changed', null)
    }
    hasConnected = true
  }

  function stop() {
    if (disposed) return
    disposed = true
    lifetime.abort()
    unsubSessionFrames?.()
    unsubSessionFrames = undefined
    unsubSessionSource?.()
    unsubSessionSource = undefined
    attachedSession = null
    eventRelay.attach(null)
    window.clearTimeout(reconnect)
    window.clearInterval(heartbeat)
    window.clearInterval(viewLeaseTimer)
    window.clearTimeout(probeTimer)
    socket?.close()
    socket = undefined
    connectStartedAt = 0
    channels.clear()
    listeners.clear()
    callbacks.clear()
    window.removeEventListener('resize', onResize)
    window.removeEventListener('focus', onFocus)
    window.removeEventListener('blur', onBlur)
    window.removeEventListener('online', onForegroundOrOnline)
    document.removeEventListener('visibilitychange', onVisibilityChange)
    window.visualViewport?.removeEventListener('resize', syncVisualViewport)
    window.visualViewport?.removeEventListener('scroll', syncVisualViewport)
    const globalWindow = window as unknown as Record<string, unknown>
    const ownsInternals = globalWindow.__TAURI_INTERNALS__ === bridgeGlobals.internals
    const ownsEventInternals = globalWindow.__TAURI_EVENT_PLUGIN_INTERNALS__ === bridgeGlobals.eventInternals
    if (ownsInternals) {
      notifyRemoteBridgeTeardown()
      document.documentElement.style.removeProperty('--kv-vvh')
      document.documentElement.style.removeProperty('--kv-vvt')
      delete document.documentElement.dataset.keyboardOpen
      delete document.documentElement.dataset.remoteWeb
      setEnvironmentCapabilities({ sessionTier: 'local_admin', hostPhysicalTools: true })
      Reflect.deleteProperty(window, '__TAURI_INTERNALS__')
    }
    if (ownsEventInternals) {
      Reflect.deleteProperty(window, '__TAURI_EVENT_PLUGIN_INTERNALS__')
    }
  }

  function revoke() {
    if (lifetime.signal.aborted) return
    // Unmount the workbench before discarding the API globals on page teardown.
    onRevoked()
    lifetime.abort()
    window.clearTimeout(reconnect)
    window.clearInterval(heartbeat)
    window.clearInterval(viewLeaseTimer)
    window.clearTimeout(probeTimer)
    socket?.close()
  }

  function scheduleReconnect() {
    if (lifetime.signal.aborted) return
    window.clearTimeout(reconnect)
    onStatusChange('reconnecting')
    reconnect = window.setTimeout(() => { void connect() }, retry)
    retry = Math.min(retry * 2, 15_000)
  }

  async function connect() {
    if (lifetime.signal.aborted || connecting) return
    connecting = true
    try {
      let socketTarget: URL | string
      if (buildSocketUrl) {
        socketTarget = await buildSocketUrl(lifetime.signal)
        if (lifetime.signal.aborted) return
      } else {
        const ticket = asRecord(await responseValue(await bridgePost('/auth/ws-ticket', undefined, lifetime.signal))).ticket
        if (lifetime.signal.aborted) return
        if (typeof ticket !== 'string') throw new Error('Missing Remote Web ticket')
        if (wsBaseUrl || httpBaseUrl) {
          const parsed = new URL(wsBaseUrl ?? httpBaseUrl!, window.location.href)
          parsed.protocol = parsed.protocol === 'https:' || parsed.protocol === 'wss:' ? 'wss:' : 'ws:'
          parsed.pathname = `${parsed.pathname.replace(/\/+$/, '')}/ws/v1`
          parsed.searchParams.set('ticket', ticket)
          socketTarget = parsed
        } else {
          const url = new URL('/ws/v1', window.location.href)
          url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:'
          url.searchParams.set('ticket', ticket)
          socketTarget = url
        }
      }
      const connection = new WebSocket(socketTarget)
      socket = connection
      connectStartedAt = Date.now()
      let acknowledged = true
      connection.onopen = () => {
        connectStartedAt = 0
        for (const event of listeners.keys()) {
          if (!event.startsWith('tauri://')) send({ type: 'listen', event })
        }
        heartbeat = window.setInterval(() => {
          if (!acknowledged) { connection.close(); return }
          acknowledged = false
          send({ type: 'ping', ts: Date.now() })
        }, 25_000)
      }
      connection.onmessage = (message) => {
        if (lifetime.signal.aborted || typeof message.data !== 'string') return
        let frame: Record<string, unknown>
        try {
          frame = asRecord(JSON.parse(message.data))
        } catch {
          return
        }
        switch (frame.type) {
          case 'hello':
            retry = 1000
            setEnvironmentCapabilities({
              sessionTier: isRemoteSessionTier(frame.sessionTier)
                ? frame.sessionTier
                : (authorizeHeaders ? 'owner_full_device' : 'session_basic'),
              hostPhysicalTools: false,
            })
            onStatusChange('connected')
            if (viewedConversationId) {
              syncSocketViewLease(viewedConversationId, true)
            }
            if (hasConnected) {
              for (const id of Array.from(channels.keys())) unregisterCallback(id)
              dispatch(RESET_EVENT, null)
              dispatch('chat-conversations-changed', null)
              dispatch('bots-changed', null)
              dispatch('scheduled-tasks-changed', null)
              dispatch('device-notifications-changed', null)
            }
            hasConnected = true
            break
          case 'pong':
            acknowledged = true
            window.clearTimeout(probeTimer)
            break
          case 'tauri_event':
          case 'chat_protocol':
          case 'shell_event':
          case 'session_revoked':
            handleInboundFrame(frame)
            break
        }
      }
      connection.onclose = (event) => {
        if (socket !== connection) return
        socket = undefined
        connectStartedAt = 0
        window.clearInterval(heartbeat)
        window.clearTimeout(probeTimer)
        if (event.code === 1008) revoke()
        else scheduleReconnect()
      }
    } catch (error) {
      if (error instanceof RemoteHttpError && error.status === 401) revoke()
      else scheduleReconnect()
    } finally {
      connecting = false
    }
  }

  function resetStaleSocket(target: WebSocket) {
    if (socket !== target) return
    socket = undefined
    connectStartedAt = 0
    window.clearInterval(heartbeat)
    window.clearTimeout(probeTimer)
    window.clearTimeout(reconnect)
    try {
      target.close()
    } catch {
      // ignore close errors on half-open sockets
    }
    retry = 1000
    onStatusChange('reconnecting')
    void connect()
  }

  function onForegroundOrOnline() {
    if (lifetime.signal.aborted || sessionSource) return
    if (socket?.readyState === WebSocket.OPEN) {
      window.clearTimeout(probeTimer)
      const current = socket
      send({ type: 'ping', ts: Date.now() })
      probeTimer = window.setTimeout(() => {
        if (socket === current && current.readyState === WebSocket.OPEN) {
          resetStaleSocket(current)
        }
      }, 2500)
      return
    }
    if (
      socket?.readyState === WebSocket.CONNECTING
      && connectStartedAt > 0
      && Date.now() - connectStartedAt >= 2500
    ) {
      resetStaleSocket(socket)
      return
    }
    if (!socket) {
      window.clearTimeout(reconnect)
      retry = 1000
      void connect()
    }
  }

  function onVisibilityChange() {
    if (document.visibilityState === 'visible') onForegroundOrOnline()
  }

  function unlisten(event: unknown, id: unknown) {
    if (typeof event !== 'string' || typeof id !== 'number') return
    const ids = listeners.get(event)
    if (!ids?.delete(id)) return
    unregisterCallback(id)
    if (ids.size > 0) return
    listeners.delete(event)
    if (sessionSource) eventRelay.remove(event)
    else if (!event.startsWith('tauri://')) send({ type: 'unlisten', event })
  }

  async function invoke(cmd: string, input: unknown = EMPTY_ARGS): Promise<unknown> {
    const args = asRecord(input)
    if (cmd.startsWith('plugin:window|') || cmd.startsWith('plugin:webview|')) {
      return browserWindowCommand(cmd.slice(cmd.indexOf('|') + 1), args)
    }
    if (cmd === 'plugin:dialog|open') {
      const target = environmentView()
      const opts = isRecord(args.options) ? args.options : args
      if (opts.directory === true) return null
      const multiple = Boolean(opts.multiple)
      const accept = buildFileAccept(opts.filters)
      const files = await pickBrowserFiles(multiple, accept)
      if (files.length === 0) return null
      const uploaded: string[] = []
      for (const file of files) {
        const isPastedImage = isSupportedPastedImageMime(file.type)
        if (file.size > MAX_BROWSER_UPLOAD_BYTES && !isPastedImage) {
          throw new Error(`文件过大（上限 10 MB）：${file.name}`)
        }
        const prepared = isPastedImage
          ? await maybeCompressImage(file)
          : { blob: file, name: file.name, mimeType: file.type || 'application/octet-stream' }
        if (prepared.blob.size > MAX_BROWSER_UPLOAD_BYTES) {
          throw new Error(`文件过大（上限 10 MB）：${file.name}`)
        }
        const dataBase64 = await fileToBase64(prepared.blob)
        requireCurrentView(target)
        if (lifetime.signal.aborted) throw new DOMException('Aborted', 'AbortError')
        const saved = isPastedImage
          ? asRecord(await invoke('chat_save_pasted_image', {
              name: prepared.name,
              mimeType: prepared.mimeType,
              dataBase64,
            }))
          : asRecord(await invoke('chat_save_pasted_attachment', {
              name: prepared.name,
              dataBase64,
            }))
        if (saved.success && typeof saved.path === 'string') {
          uploaded.push(saved.path)
        } else {
          throw new Error(typeof saved.error === 'string' ? saved.error : `上传失败：${file.name}`)
        }
      }
      if (uploaded.length === 0) return null
      return multiple ? uploaded : uploaded[0]
    }
    if (cmd.startsWith('plugin:dialog|')) return null
    switch (cmd) {
      case 'plugin:event|listen': {
        const { event, handler } = args
        if (typeof event !== 'string' || typeof handler !== 'number' || !callbacks.has(handler)) {
          throw new Error('Invalid Remote Web event listener')
        }
        const ids = listeners.get(event) ?? new Set<number>()
        if (sessionSource) eventRelay.listen(event)
        else if (!ids.size && !event.startsWith('tauri://')) send({ type: 'listen', event })
        ids.add(handler)
        listeners.set(event, ids)
        return handler
      }
      case 'plugin:event|unlisten':
        unlisten(args.event, args.eventId)
        return null
      case 'plugin:event|emit':
      case 'plugin:event|emit_to':
        if (typeof args.event === 'string') dispatch(args.event, args.payload)
        return null
      case 'plugin:app|version':
        return appVersion
      case 'plugin:app|set_app_theme':
      case 'chat_remember_last_route':
      case 'chat_report_notification_view':
        syncSocketViewLease(parseViewedConversationRoute(args.route, args.viewing))
        return null
      case 'chat_window_set_opaque':
      case 'chat_traffic_light_center_y':
      case 'dock_workspace_watch_set':
      case 'notes_dir_path':
        return null
      case 'chat_window_apply_mica':
      case 'chat_window_set_material_appearance':
        return false
      case 'chat_list_conversation_popouts':
      case 'dock_available_editors':
        return []
      case 'chat_take_external_sends':
        return { success: true, requests: [], pendingLeased: false }
      case 'chat_ack_external_send':
      case 'chat_release_external_sends':
        return { success: true }
      case 'chat_renew_external_sends':
        return { success: true, renewed: 0 }
      case 'chat_write_clipboard_text': {
        if (typeof args.text === 'string') {
          await copyToClipboard(args.text)
        }
        return null
      }
      case 'open_external': {
        if (typeof args.url !== 'string') throw new Error('Invalid external URL')
        const href = new URL(args.url)
        if (['https:', 'http:', 'mailto:'].includes(href.protocol)) {
          window.open(href.href, '_blank', 'noopener,noreferrer')
          return null
        }
        throw new Error('Unsupported external URL')
      }
      case 'open_html_render': {
        if (typeof args.conversationId !== 'string' || typeof args.attachmentId !== 'string') {
          throw new Error('Invalid HTML render reference')
        }
        const renderPath = `render/${args.conversationId}/${args.attachmentId}`
        const resolved = sessionSource
          ? sessionSource.resolveAssetUrl(renderPath, 'kivio-preview')
          : resolveAssetUrl?.(renderPath, 'kivio-preview') ?? previewUrl(renderPath)
        if (!resolved) throw new Error('设备尚未连接，请稍后重试。')
        window.open(resolved, '_blank', 'noopener,noreferrer')
        return null
      }
      case 'chat_protocol_subscribe': {
        const id = channelId(args.channel)
        if (id === undefined || !callbacks.has(id)) throw new Error('Invalid chat protocol channel')
        const conversationId = typeof args.conversationId === 'string' ? args.conversationId : null
        for (const [existingId, existing] of channels) {
          if (existingId !== id && existing.conversationId === conversationId) {
            unregisterCallback(existingId)
          }
        }
        if (!channels.has(id)) {
          channels.set(id, { id, index: 0, conversationId })
        }
        return null
      }
    }
    if (sessionSource) {
      return invokeEnvironmentRpc(sessionSource, cmd, args, lifetime.signal)
    }
    const commandId = commandIdFor(cmd, args)
    try {
      const payload = commandId ? { cmd, args, commandId } : { cmd, args }
      const response = await bridgePost('/rpc', payload, lifetime.signal, commandId)
      return await (response.ok ? readRpcResult(response) : responseValue(response))
    } catch (error) {
      if (error instanceof RemoteHttpError) {
        if (error.status === 401) revoke()
        if (commandId && (error.status === 408 || error.status === 409 || error.status >= 500)) {
          throw new UnconfirmedCommandError()
        }
        if (error.code) {
          throw error
        }
        // Tauri rejects with the command's original value, including objects.
        throw error.detail ?? error
      }
      if (commandId && !lifetime.signal.aborted && error instanceof TypeError) {
        throw new UnconfirmedCommandError('连接中断，请在原设备确认操作结果后再重试。')
      }
      throw error
    }
  }

  function syncVisualViewport() {
    const isNarrow = window.innerWidth <= 767
    const vv = window.visualViewport
    if (!isNarrow || !vv) {
      document.documentElement.style.removeProperty('--kv-vvh')
      document.documentElement.style.removeProperty('--kv-vvt')
      delete document.documentElement.dataset.keyboardOpen
      return
    }
    const height = Math.max(240, Math.round(vv.height))
    const offsetTop = Math.max(0, Math.round(vv.offsetTop))
    const keyboardOpen = window.innerHeight - vv.height > 120
    document.documentElement.style.setProperty('--kv-vvh', `${height}px`)
    document.documentElement.style.setProperty('--kv-vvt', `${offsetTop}px`)
    if (keyboardOpen) {
      document.documentElement.dataset.keyboardOpen = '1'
      if (window.scrollY > 0) window.scrollTo(0, 0)
    } else {
      delete document.documentElement.dataset.keyboardOpen
    }
  }

  const onResize = () => {
    syncVisualViewport()
    dispatch('tauri://resize', { width: window.innerWidth, height: window.innerHeight })
  }
  const onFocus = () => dispatch('tauri://focus', null)
  const onBlur = () => dispatch('tauri://blur', null)
  window.addEventListener('resize', onResize)
  window.addEventListener('focus', onFocus)
  window.addEventListener('blur', onBlur)
  window.addEventListener('online', onForegroundOrOnline)
  document.addEventListener('visibilitychange', onVisibilityChange)
  window.visualViewport?.addEventListener('resize', syncVisualViewport)
  window.visualViewport?.addEventListener('scroll', syncVisualViewport)
  syncVisualViewport()
  const replacingExistingBridge = '__TAURI_INTERNALS__' in window
  bridgeGlobals.internals = {
    invoke, metadata: METADATA, unregisterCallback, runCallback,
    transformCallback(callback: Callback = () => {}, once = false) {
      const id = ++callbackId
      callbacks.set(id, { callback, once })
      return id
    },
    convertFileSrc: (path: string, protocol?: string) => {
      if (sessionSource) {
        const signed = sessionSource.resolveAssetUrl(path, protocol)
        return signed ?? ''
      }
      const customSigned = resolveAssetUrl?.(path, protocol)
      if (customSigned) return customSigned
      if (protocol === 'kivio-preview') {
        return (httpBaseUrl || sessionSource)
          ? `${endpointUrl('/preview')}?path=${encodeURIComponent(path)}`
          : previewUrl(path)
      }
      const cachedSigned = signedAssets.get(path)
      if (cachedSigned && cachedSigned.expiresAt > Date.now() + 30_000) {
        return cachedSigned.url
      }
      if (httpBaseUrl || authorizeHeaders) {
        // Asynchronously prefetch HMAC-signed 30-min bucketed asset URL for cross-origin / DPoP routes
        void invoke('remote_sign_asset_url', { path })
          .then((raw) => {
            const rec = asRecord(raw)
            if (typeof rec.url === 'string' && typeof rec.expiresAt === 'number') {
              const resolvedUrl =
                rec.url.startsWith('http://') || rec.url.startsWith('https://')
                  ? rec.url
                  : new URL(rec.url, httpBaseUrl || window.location.origin).toString()
              signedAssets.set(path, { url: resolvedUrl, expiresAt: rec.expiresAt })
            }
          })
          .catch(() => {})
        return `${endpointUrl('/asset')}?path=${encodeURIComponent(path)}`
      }
      return `${API}/asset?path=${encodeURIComponent(path)}`
    },
  }
  bridgeGlobals.eventInternals = { unregisterListener: unlisten }
  Object.defineProperty(window, '__TAURI_INTERNALS__', {
    configurable: true,
    value: bridgeGlobals.internals,
  })
  Object.defineProperty(window, '__TAURI_EVENT_PLUGIN_INTERNALS__', {
    configurable: true,
    value: bridgeGlobals.eventInternals,
  })
  if (replacingExistingBridge) {
    notifyRemoteBridgeTeardown()
  }
  document.documentElement.dataset.remoteWeb = '1'
  if (/^#(?:translator|lens)(?:\?.*)?$/.test(window.location.hash) || !window.location.hash) {
    window.history.replaceState(window.history.state, '', '#chat')
  }
  onStatusChange('connecting')
  if (sessionSource) {
    unsubSessionSource = sessionSource.subscribeEditorSession(syncBoundSession)
    syncBoundSession()
  } else {
    setEnvironmentCapabilities({
      sessionTier: authorizeHeaders ? 'owner_full_device' : 'session_basic',
      hostPhysicalTools: false,
    })
    void connect()
  }
  return stop
}
