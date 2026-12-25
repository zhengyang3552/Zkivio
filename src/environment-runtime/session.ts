import {
  InvalidRpcResultError,
  isRemoteSessionTier,
  parseRemotePolicyError,
  readRpcResult,
  RemoteHttpError,
  UnconfirmedCommandError,
  type ExecutionEnvironmentCapabilities,
  type ExecutionEnvironmentDescriptor,
  type ExecutionEnvironmentPlatform,
  type RemoteSessionTier,
  type ReportedDirectEndpoint,
} from '../api/environmentContracts'
import type { EnvironmentAuthorizationService } from './authorization'
import { recordServerClock } from './clock'
import { joinBaseUrlPath } from './hostClassification'
import {
  ConnectionBlockedError,
  ConnectionTransientError,
  deriveFallbackSessionTier,
  isConnectionAttemptError,
  type ConnectionAttemptError,
  type PreparedConnection,
  type PreparedHttpAuthorization,
} from './model'

export const DEFAULT_SOCKET_ACK_WINDOW = 16
export const DEFAULT_PING_INTERVAL_MS = 5_000
export const DEFAULT_PING_TIMEOUT_MS = 15_000
export const DEFAULT_RPC_TIMEOUT_MS = 30_000
export const DEFAULT_RELAY_RPC_TIMEOUT_MS = 45_000
export const MAX_CONCURRENT_FRAME_PARTS = 64
export const MAX_TOTAL_FRAME_PART_BYTES = 32 * 1024 * 1024
export const FRAME_PART_ASSEMBLY_TTL_MS = 30_000
export const CLIENT_PING_FRAME = '{"_tag":"Ping"}'

const partTextEncoder = typeof TextEncoder !== 'undefined' ? new TextEncoder() : null

function measureFramePartBytes(chunk: string): number {
  return partTextEncoder ? partTextEncoder.encode(chunk).byteLength : chunk.length * 2
}

export interface WebSocketLike {
  readonly readyState: number
  onopen: ((ev: unknown) => void) | null
  onmessage: ((ev: { readonly data: unknown }) => void) | null
  onclose: ((ev: { readonly code?: number; readonly reason?: string }) => void) | null
  onerror: ((ev: unknown) => void) | null
  send(data: string): void
  close(code?: number, reason?: string): void
}

export type WebSocketFactory = (url: string) => WebSocketLike

export interface SessionHelloPayload {
  readonly protocolVersion: number
  readonly sessionId?: string
  readonly environmentId?: string
  readonly serverTimeMs?: number
  readonly directEndpoints?: ReadonlyArray<ReportedDirectEndpoint>
  readonly ackWindow?: number
  readonly workspaceWatch?: boolean
  readonly sessionTier?: RemoteSessionTier
}

/**
 * Non-sensitive host configuration and capability metadata persisted in IndexedDB
 * (`server-config` store) so reconnect/reload has the last known host profile before
 * live handshake completes. Never includes credentials, tokens, or session IDs.
 */
export interface CachedServerConfig {
  readonly environmentId: string
  readonly label: string
  readonly serverVersion: string
  readonly protocolVersion?: number
  readonly dbMigration?: string | number | null
  readonly platform: ExecutionEnvironmentPlatform
  readonly alwaysOn?: boolean | null
  readonly capabilities: ExecutionEnvironmentCapabilities
  readonly ackWindow?: number
  readonly workspaceWatch?: boolean
}

export interface ServerConfigCacheAdapter {
  loadServerConfig<T = unknown>(
    environmentId: string,
    validate?: (payload: unknown) => payload is T,
  ): Promise<T | null>
  saveServerConfig<T = unknown>(environmentId: string, config: T): Promise<boolean>
}

function sanitizeCapabilities(
  capabilities: ExecutionEnvironmentCapabilities | undefined,
): ExecutionEnvironmentCapabilities {
  const clean: ExecutionEnvironmentCapabilities = {}
  if (!capabilities) return clean
  for (const [key, value] of Object.entries(capabilities)) {
    if (
      typeof value === 'boolean' ||
      (typeof value === 'number' && Number.isFinite(value)) ||
      typeof value === 'string'
    ) {
      clean[key] = value
    }
  }
  return clean
}

export function isCachedServerConfig(value: unknown): value is CachedServerConfig {
  if (!isRecord(value)) return false
  if (typeof value.environmentId !== 'string' || !value.environmentId.trim()) return false
  if (typeof value.label !== 'string') return false
  if (typeof value.serverVersion !== 'string') return false
  if (
    value.protocolVersion !== undefined &&
    (typeof value.protocolVersion !== 'number' || !Number.isFinite(value.protocolVersion))
  ) {
    return false
  }
  if (
    value.dbMigration !== undefined &&
    value.dbMigration !== null &&
    typeof value.dbMigration !== 'string' &&
    typeof value.dbMigration !== 'number'
  ) {
    return false
  }
  if (
    !isRecord(value.platform) ||
    typeof value.platform.os !== 'string' ||
    typeof value.platform.arch !== 'string'
  ) {
    return false
  }
  if (
    value.platform.machine !== undefined &&
    value.platform.machine !== null &&
    typeof value.platform.machine !== 'string'
  ) {
    return false
  }
  if (
    value.alwaysOn !== undefined &&
    value.alwaysOn !== null &&
    typeof value.alwaysOn !== 'boolean'
  ) {
    return false
  }
  if (!isRecord(value.capabilities)) return false
  if (
    value.ackWindow !== undefined &&
    (typeof value.ackWindow !== 'number' || !Number.isFinite(value.ackWindow))
  ) {
    return false
  }
  if (value.workspaceWatch !== undefined && typeof value.workspaceWatch !== 'boolean') {
    return false
  }
  return true
}

export function buildCachedServerConfig(
  descriptor: ExecutionEnvironmentDescriptor,
  hello?: Pick<SessionHelloPayload, 'protocolVersion' | 'ackWindow' | 'workspaceWatch'>,
): CachedServerConfig {
  const dbMigration =
    descriptor.dbMigration !== undefined
      ? descriptor.dbMigration
      : descriptor.databaseMigration !== undefined
        ? descriptor.databaseMigration
        : null
  const protocolVersion =
    hello?.protocolVersion ??
    descriptor.protocolVersion ??
    descriptor.orchestrationProtocolVersion
  const ackWindow = hello?.ackWindow ?? descriptor.capabilities?.wsAckWindow
  return {
    environmentId: descriptor.environmentId,
    label: descriptor.label,
    serverVersion: descriptor.serverVersion,
    ...(protocolVersion !== undefined ? { protocolVersion } : {}),
    dbMigration,
    platform: {
      os: descriptor.platform.os,
      arch: descriptor.platform.arch,
      ...(descriptor.platform.machine !== undefined ? { machine: descriptor.platform.machine } : {}),
    },
    ...(descriptor.alwaysOn !== undefined ? { alwaysOn: descriptor.alwaysOn } : {}),
    capabilities: sanitizeCapabilities(descriptor.capabilities),
    ...(typeof ackWindow === 'number' && Number.isFinite(ackWindow) ? { ackWindow } : {}),
    ...(hello?.workspaceWatch !== undefined ? { workspaceWatch: hello.workspaceWatch } : {}),
  }
}

/**
 * Freeze-safe idle-only client ping state machine (`withIdleOnlyClientPings`).
 *
 * CRITICAL INVARIANT:
 * A ping timeout is armed only after a probe has actually been sent.
 * If background tab throttling or mobile suspension freezes timers for minutes, no Ping
 * was sent before wakeup, so waking up sends a Ping first rather than falsely killing a healthy socket!
 */
export class IdleOnlyClientPingController {
  private lastInboundMs: number
  private firstPingSentMs: number | null = null
  private lastPingSentMs: number | null = null
  private usedWakeGrace = false
  private timer: ReturnType<typeof setTimeout> | null = null
  private stopped = false

  private readonly pingIntervalMs: number
  private readonly pingTimeoutMs: number
  private readonly probeReplyWindowMs: number
  private readonly now: () => number
  private readonly sendPing: (fresh: boolean) => void
  private readonly onPingTimeout: () => void

  constructor(options: {
    readonly pingIntervalMs?: number
    readonly pingTimeoutMs?: number
    readonly now?: () => number
    readonly sendPing: (fresh: boolean) => void
    readonly onPingTimeout: () => void
  }) {
    this.pingIntervalMs = options.pingIntervalMs ?? DEFAULT_PING_INTERVAL_MS
    this.pingTimeoutMs = options.pingTimeoutMs ?? DEFAULT_PING_TIMEOUT_MS
    this.probeReplyWindowMs = Math.min(this.pingIntervalMs, this.pingTimeoutMs)
    this.now = options.now ?? (() => performance.now())
    this.sendPing = options.sendPing
    this.onPingTimeout = options.onPingTimeout
    this.lastInboundMs = this.now()
  }

  start(): void {
    if (this.stopped) return
    this.scheduleNext()
  }

  recordInbound(): void {
    if (this.stopped) return
    this.lastInboundMs = this.now()
    this.firstPingSentMs = null
    this.lastPingSentMs = null
    this.usedWakeGrace = false
    this.scheduleNext()
  }

  /** Exposed for deterministic unit testing as well as timer callbacks. */
  tick(): void {
    if (this.stopped) return
    if (this.timer !== null) {
      clearTimeout(this.timer)
      this.timer = null
    }
    const now = this.now()
    if (this.firstPingSentMs !== null) {
      // A timer suspended with a probe in flight can run before queued
      // responses on wake. Grant one fresh window until we hear back.
      if (!this.usedWakeGrace && this.lastPingSentMs !== null &&
          now - this.lastPingSentMs > this.pingTimeoutMs + this.pingIntervalMs) {
        this.usedWakeGrace = true
        this.firstPingSentMs = this.lastPingSentMs = now
        this.sendPing(true)
        this.scheduleNext()
        return
      }
      const timeoutAt = Math.max(
        this.lastInboundMs + this.pingTimeoutMs,
        this.firstPingSentMs + this.probeReplyWindowMs,
      )
      if (now >= timeoutAt) {
        this.stop()
        this.onPingTimeout()
        return
      }
      const nextPingAt = (this.lastPingSentMs ?? this.firstPingSentMs) + this.pingIntervalMs
      if (now >= nextPingAt) {
        this.lastPingSentMs = now
        this.sendPing(false)
      }
      this.scheduleNext()
      return
    }

    const nextPingAt = this.lastInboundMs + this.pingIntervalMs
    if (now >= nextPingAt) {
      this.firstPingSentMs = now
      this.lastPingSentMs = now
      this.sendPing(true)
    }
    this.scheduleNext()
  }

  private scheduleNext(): void {
    if (this.stopped) return
    if (this.timer !== null) {
      clearTimeout(this.timer)
      this.timer = null
    }
    const now = this.now()
    let wakeAt: number
    if (this.firstPingSentMs !== null) {
      const timeoutAt = Math.max(
        this.lastInboundMs + this.pingTimeoutMs,
        this.firstPingSentMs + this.probeReplyWindowMs,
      )
      const nextPingAt = (this.lastPingSentMs ?? this.firstPingSentMs) + this.pingIntervalMs
      wakeAt = Math.min(timeoutAt, nextPingAt)
    } else {
      wakeAt = this.lastInboundMs + this.pingIntervalMs
    }
    const delay = Math.max(1, Math.ceil(wakeAt - now))
    this.timer = setTimeout(() => this.tick(), delay)
  }

  stop(): void {
    if (this.stopped) return
    this.stopped = true
    if (this.timer !== null) {
      clearTimeout(this.timer)
      this.timer = null
    }
  }
}

/**
 * Sliding-window ACK tracker (`wsAckWindow`): batches stream chunk ACKs up to
 * the server-advertised `ackWindow` (capped at 16) to maximize throughput on high-RTT links.
 */
export class SlidingWindowAckTracker {
  private windowSize: number
  private readonly unackedByStream = new Map<string, number>()

  constructor(advertisedWindow?: number) {
    this.windowSize = SlidingWindowAckTracker.resolveWindow(advertisedWindow)
  }

  static resolveWindow(advertised: number | undefined): number {
    if (advertised === undefined || !Number.isFinite(advertised)) return 1
    return Math.max(1, Math.min(Math.floor(advertised), DEFAULT_SOCKET_ACK_WINDOW))
  }

  setWindowSize(advertised: number | undefined): void {
    this.windowSize = SlidingWindowAckTracker.resolveWindow(advertised)
  }

  getWindowSize(): number {
    return this.windowSize
  }

  /** Returns the ACK count to flush immediately, or `0` if still accumulating within window. */
  recordInboundChunk(streamId: string, count = 1): number {
    if (this.windowSize <= 1) return 1
    const next = (this.unackedByStream.get(streamId) ?? 0) + count
    if (next >= this.windowSize) {
      this.unackedByStream.set(streamId, 0)
      return next
    }
    this.unackedByStream.set(streamId, next)
    return 0
  }

  clearStream(streamId: string): void {
    this.unackedByStream.delete(streamId)
  }

  clearAll(): void {
    this.unackedByStream.clear()
  }
}

export interface AuthorizedFetchInit extends RequestInit {
  /** Keep the HTTP request alive if the server closes the session WebSocket mid-flight (e.g. logout). */
  readonly surviveSessionClose?: boolean
}

export interface EnvironmentRpcSession {
  readonly prepared: PreparedConnection
  readonly ready: Promise<SessionHelloPayload>
  readonly closed: Promise<ConnectionAttemptError>
  getInboundFrames(): number
  isAwaitingReply(): boolean
  getSessionTier?(): RemoteSessionTier
  getServerConfig?(): CachedServerConfig | null
  updateHttpAuthorization(nextAuth: PreparedHttpAuthorization): void
  probe(signal?: AbortSignal): Promise<void>
  sendFrame(frame: Record<string, unknown>): void
  subscribeFrames(listener: (frame: Record<string, unknown>) => void): () => void
  onEndpointsReported(listener: (endpoints: ReadonlyArray<ReportedDirectEndpoint>) => void): () => void
  invokeRpc<T = unknown>(
    cmd: string,
    args?: Record<string, unknown>,
    options?: { readonly commandId?: string; readonly signal?: AbortSignal },
  ): Promise<T>
  fetchAuthorized(path: string, init?: AuthorizedFetchInit): Promise<Response>
  close(): void
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

// Keep relay capacity for navigation, file reads and commands. Only
// independent, read-only background queries enter this queue.
const backgroundReads = new Set([
  'chat_skills_list', 'chat_mcp_list_tools', 'chat_get_assistants', 'bots_get_snapshot',
  'chat_get_pending_delegation_parents', 'scheduled_tasks_snapshot', 'dock_git_snapshot',
  'dock_git_branches', 'dock_project_repositories', 'get_model_database',
])

export interface OpenRpcSessionOptions {
  readonly prepared: PreparedConnection
  readonly auth: EnvironmentAuthorizationService
  readonly createWebSocket?: WebSocketFactory
  readonly fetchImpl?: typeof fetch
  readonly pingIntervalMs?: number
  readonly pingTimeoutMs?: number
  readonly rpcTimeoutMs?: number
  readonly maxConcurrentFrameParts?: number
  readonly maxTotalFramePartBytes?: number
  readonly framePartAssemblyTtlMs?: number
  readonly monotonicNow?: () => number
  readonly wallNow?: () => number
  readonly cachedServerConfig?: CachedServerConfig | null
  readonly serverConfigCache?: ServerConfigCacheAdapter
  readonly refreshHttpAuthorization?: (
    rejectedAccessToken?: string,
    signal?: AbortSignal,
  ) => Promise<PreparedHttpAuthorization>
}

export function openEnvironmentRpcSession(options: OpenRpcSessionOptions): EnvironmentRpcSession {
  const { prepared, auth } = options
  const via: 'relay' | 'direct' = prepared.target.kind === 'KivioLink' ? 'relay' : 'direct'
  const wsFactory: WebSocketFactory =
    options.createWebSocket ?? ((url: string) => new WebSocket(url) as unknown as WebSocketLike)
  const fetchFn = options.fetchImpl ?? ((input, init) => fetch(input, init))
  const monoNow = options.monotonicNow ?? (() => performance.now())
  const wallNow = options.wallNow ?? (() => Date.now())
  const rpcTimeoutMs =
    options.rpcTimeoutMs ?? (via === 'relay' ? DEFAULT_RELAY_RPC_TIMEOUT_MS : DEFAULT_RPC_TIMEOUT_MS)
  const maxConcurrentFrameParts = options.maxConcurrentFrameParts ?? MAX_CONCURRENT_FRAME_PARTS
  const maxTotalFramePartBytes = options.maxTotalFramePartBytes ?? MAX_TOTAL_FRAME_PART_BYTES
  const framePartAssemblyTtlMs = options.framePartAssemblyTtlMs ?? FRAME_PART_ASSEMBLY_TTL_MS

  let currentHttpAuth = prepared.httpAuthorization
  let authRefreshInFlight: Promise<PreparedHttpAuthorization> | null = null
  let sessionTier: RemoteSessionTier = deriveFallbackSessionTier(prepared.httpAuthorization)
  let inboundFrames = 0
  let awaitingReply = false
  const sessionAbort = new AbortController()
  const activeReads = new Set<AbortController>()
  let running = 0
  let background = 0
  const waiting = new Set<() => void>()
  function takeSlot(cmd: string, signal: AbortSignal) {
    const catalog = cmd === 'get_model_database'
    return new Promise<void>((resolve, reject) => {
      const start = () => {
        if (!signal.aborted && (background >= 2 || (catalog && running > 0))) return
        waiting.delete(start)
        signal.removeEventListener('abort', start)
        if (signal.aborted) return reject(new DOMException('Aborted', 'AbortError'))
        background++
        running++
        resolve()
      }
      waiting.add(start)
      signal.addEventListener('abort', start, { once: true })
      start()
    })
  }
  let closed = false
  let opened = false
  let pingTimedOut = false
  let probeCounter = 0
  let idleProbeId: string | undefined
  let shellBootstrapSequence: number | undefined
  let lastAppliedSequence: number | undefined
  let openingSubscription: string | undefined

  const frameListeners = new Set<(frame: Record<string, unknown>) => void>()
  const endpointListeners = new Set<(endpoints: ReadonlyArray<ReportedDirectEndpoint>) => void>()
  const pendingProbes = new Map<
    string,
    { readonly requestedAtMs: number; readonly resolve: () => void; readonly reject: (err: Error) => void }
  >()
  interface PartBufferEntry {
    readonly chunks: string[]
    bytes: number
    updatedAtMs: number
  }
  const partBuffers = new Map<string, PartBufferEntry>()
  const droppedPartIds = new Set<string>()
  let totalPartBufferBytes = 0
  let partCleanupTimer: ReturnType<typeof setTimeout> | null = null

  const recordDroppedPartId = (partId: string) => {
    if (droppedPartIds.size >= 256) {
      const oldest = droppedPartIds.values().next().value
      if (oldest !== undefined) droppedPartIds.delete(oldest)
    }
    droppedPartIds.add(partId)
  }

  const deletePartBuffer = (partId: string, markDropped: boolean) => {
    const existing = partBuffers.get(partId)
    if (existing) {
      partBuffers.delete(partId)
      totalPartBufferBytes = Math.max(0, totalPartBufferBytes - existing.bytes)
    }
    if (markDropped) recordDroppedPartId(partId)
  }

  const schedulePartCleanup = () => {
    if (partCleanupTimer !== null) {
      clearTimeout(partCleanupTimer)
      partCleanupTimer = null
    }
    if (closed || partBuffers.size === 0 || framePartAssemblyTtlMs <= 0) return
    let oldestUpdated = Infinity
    for (const entry of partBuffers.values()) {
      if (entry.updatedAtMs < oldestUpdated) oldestUpdated = entry.updatedAtMs
    }
    const delay = Math.max(1, Math.ceil(oldestUpdated + framePartAssemblyTtlMs - monoNow()))
    partCleanupTimer = setTimeout(() => {
      partCleanupTimer = null
      pruneExpiredPartBuffers(monoNow())
      schedulePartCleanup()
    }, delay)
  }

  const pruneExpiredPartBuffers = (now: number) => {
    if (framePartAssemblyTtlMs <= 0 || partBuffers.size === 0) return
    for (const [partId, entry] of [...partBuffers.entries()]) {
      if (now - entry.updatedAtMs >= framePartAssemblyTtlMs) {
        deletePartBuffer(partId, true)
      }
    }
  }
  let currentServerConfig: CachedServerConfig | null =
    prepared.descriptor && prepared.descriptor.environmentId === prepared.environmentId
      ? buildCachedServerConfig(prepared.descriptor)
      : options.cachedServerConfig &&
          options.cachedServerConfig.environmentId === prepared.environmentId
        ? options.cachedServerConfig
        : null
  let liveHandshakeCompleted = false
  let ackWindowUpdatedByLive = false
  const initialAckWindow =
    prepared.descriptor?.capabilities.wsAckWindow ??
    currentServerConfig?.ackWindow ??
    currentServerConfig?.capabilities.wsAckWindow
  const ackTracker = new SlidingWindowAckTracker(initialAckWindow)

  if (!currentServerConfig && options.serverConfigCache) {
    void options.serverConfigCache
      .loadServerConfig(prepared.environmentId, isCachedServerConfig)
      .then((cached) => {
        if (
          closed ||
          liveHandshakeCompleted ||
          !cached ||
          cached.environmentId !== prepared.environmentId
        ) {
          return
        }
        currentServerConfig = cached
        if (!ackWindowUpdatedByLive) {
          const cachedWindow = cached.ackWindow ?? cached.capabilities.wsAckWindow
          if (typeof cachedWindow === 'number' && Number.isFinite(cachedWindow)) {
            ackTracker.setWindowSize(cachedWindow)
          }
        }
      })
      .catch(() => {})
  }

  let resolveReady!: (hello: SessionHelloPayload) => void
  let rejectReady!: (err: ConnectionAttemptError) => void
  let readySettled = false
  const ready = new Promise<SessionHelloPayload>((resolve, reject) => {
    resolveReady = (hello) => {
      if (readySettled) return
      readySettled = true
      resolve(hello)
    }
    rejectReady = (err) => {
      if (readySettled) return
      readySettled = true
      reject(err)
    }
  })

  let resolveClosed!: (err: ConnectionAttemptError) => void
  let closedSettled = false
  const closedPromise = new Promise<ConnectionAttemptError>((resolve) => {
    resolveClosed = (err) => {
      if (closedSettled) return
      closedSettled = true
      resolve(err)
    }
  })
  // Prevent unhandled rejection when caller checks `ready` later
  void ready.catch(() => {})

  const socket = wsFactory(prepared.socketUrl)
  const connectRequestedAtMs = wallNow()

  const sendRaw = (raw: string) => {
    if (!closed && socket.readyState === 1) {
      socket.send(raw)
    }
  }

  const finishWithFailure = (error: ConnectionAttemptError, byClient = false) => {
    if (closed) return
    closed = true
    sessionAbort.abort()
    for (const read of activeReads) read.abort()
    activeReads.clear()
    pingController.stop()
    openingSubscription = undefined
    ackTracker.clearAll()
    if (partCleanupTimer !== null) {
      clearTimeout(partCleanupTimer)
      partCleanupTimer = null
    }
    partBuffers.clear()
    droppedPartIds.clear()
    totalPartBufferBytes = 0
    for (const pending of pendingProbes.values()) {
      pending.reject(error)
    }
    pendingProbes.clear()
    awaitingReply = false
    frameListeners.clear()
    endpointListeners.clear()
    try {
      if (byClient) socket.close(1000, 'client_close')
      else socket.close()
    } catch {
      // Ignore half-open socket close error
    }
    rejectReady(error)
    resolveClosed(error)
  }

  const pingController = new IdleOnlyClientPingController({
    pingIntervalMs: options.pingIntervalMs,
    // A tunnel multiplexes large HTTP replies and WebSocket pongs. Keep
    // probing, but tolerate one additional timeout window on that hop.
    pingTimeoutMs: options.pingTimeoutMs ?? (via === 'relay' ? DEFAULT_PING_TIMEOUT_MS * 2 : undefined),
    now: options.monotonicNow,
    sendPing: fresh => {
      if (!readySettled) return sendRaw(CLIENT_PING_FRAME)
      if (fresh || !idleProbeId) idleProbeId = `idle-${++probeCounter}`
      sendRaw(JSON.stringify({ _tag: 'ServerProbe', type: 'probe', probeId: idleProbeId, id: idleProbeId }))
    },
    onPingTimeout: () => {
      pingTimedOut = true
      finishWithFailure(
        new ConnectionTransientError({
          reason: 'timeout',
          detail: `${prepared.label} stopped responding to WebSocket pings.`,
          hop: via === 'relay' ? 'tunnel' : 'server',
          via,
        }),
      )
    },
  })

  socket.onopen = () => {
    if (closed) return
    opened = true
    pingController.start()
    if (openingSubscription) {
      sendRaw(openingSubscription)
      openingSubscription = undefined
    }
  }

  const handleDecodedFrame = (frame: Record<string, unknown>) => {
    const receivedAtMs = wallNow()

    // 1. Pong / Probe ACK
    if (
      frame._tag === 'Pong' ||
      frame.type === 'pong' ||
      frame._tag === 'ServerProbeAck' ||
      frame.type === 'probe_ack'
    ) {
      const serverTimeMs =
        typeof frame.serverTimeMs === 'number'
          ? frame.serverTimeMs
          : typeof frame.serverTime === 'number'
            ? frame.serverTime
            : undefined
      const probeId =
        typeof frame.probeId === 'string'
          ? frame.probeId
          : typeof frame.id === 'string'
            ? frame.id
            : undefined
      if (probeId && probeId === idleProbeId) {
        idleProbeId = undefined
        pingController.recordInbound()
      } else if (probeId && pendingProbes.has(probeId)) {
        const matched = pendingProbes.get(probeId)!
        pendingProbes.delete(probeId)
        if (serverTimeMs !== undefined) {
          recordServerClock(prepared.environmentId, {
            serverTimeMs,
            requestedAtMs: matched.requestedAtMs,
            receivedAtMs,
          })
        }
        matched.resolve()
      }
      // Heartbeat pongs and late acknowledgements cannot confirm a new probe.
      awaitingReply = pendingProbes.size > 0
      return
    }

    // 2. Initial Hello
    if (frame.type === 'hello') {
      const reportedEnvId =
        typeof frame.environmentId === 'string' ? frame.environmentId : undefined
      if (reportedEnvId && reportedEnvId !== prepared.environmentId) {
        finishWithFailure(
          new ConnectionBlockedError({
            reason: 'configuration',
            detail: `Expected environment ${prepared.environmentId}, but WebSocket hello reported ${reportedEnvId}.`,
            hop: 'server',
            via,
          }),
        )
        return
      }
      const serverTimeMs =
        typeof frame.serverTimeMs === 'number'
          ? frame.serverTimeMs
          : typeof frame.serverTime === 'number'
            ? frame.serverTime
            : undefined
      if (serverTimeMs !== undefined) {
        recordServerClock(prepared.environmentId, {
          serverTimeMs,
          requestedAtMs: connectRequestedAtMs,
          receivedAtMs,
        })
      }
      if (typeof frame.ackWindow === 'number') {
        ackWindowUpdatedByLive = true
        ackTracker.setWindowSize(frame.ackWindow)
      }
      const directEndpoints = Array.isArray(frame.directEndpoints)
        ? (frame.directEndpoints as ReportedDirectEndpoint[])
        : undefined
      if (directEndpoints && directEndpoints.length > 0) {
        for (const listener of endpointListeners) listener(directEndpoints)
      }
      const reportedSessionTier = isRemoteSessionTier(frame.sessionTier)
        ? frame.sessionTier
        : deriveFallbackSessionTier(currentHttpAuth)
      sessionTier = reportedSessionTier
      const helloPayload: SessionHelloPayload = {
        protocolVersion: typeof frame.protocolVersion === 'number' ? frame.protocolVersion : 1,
        sessionId: typeof frame.sessionId === 'string' ? frame.sessionId : undefined,
        environmentId: reportedEnvId ?? prepared.environmentId,
        serverTimeMs,
        directEndpoints,
        ...(frame.workspaceWatch === true ? { workspaceWatch: true } : {}),
        ackWindow: typeof frame.ackWindow === 'number' ? frame.ackWindow : undefined,
        sessionTier: reportedSessionTier,
      }
      liveHandshakeCompleted = true
      if (prepared.descriptor && prepared.descriptor.environmentId === prepared.environmentId) {
        currentServerConfig = buildCachedServerConfig(prepared.descriptor, helloPayload)
      } else if (currentServerConfig) {
        currentServerConfig = {
          ...currentServerConfig,
          protocolVersion: helloPayload.protocolVersion,
          ...(helloPayload.ackWindow !== undefined ? { ackWindow: helloPayload.ackWindow } : {}),
          ...(helloPayload.workspaceWatch !== undefined
            ? { workspaceWatch: helloPayload.workspaceWatch }
            : {}),
        }
      } else {
        currentServerConfig = {
          environmentId: prepared.environmentId,
          label: prepared.label,
          serverVersion: 'unknown',
          protocolVersion: helloPayload.protocolVersion,
          platform: { os: 'unknown', arch: 'other' },
          capabilities: {},
          ...(helloPayload.ackWindow !== undefined ? { ackWindow: helloPayload.ackWindow } : {}),
          ...(helloPayload.workspaceWatch !== undefined
            ? { workspaceWatch: helloPayload.workspaceWatch }
            : {}),
        }
      }
      if (options.serverConfigCache) {
        void options.serverConfigCache
          .saveServerConfig(prepared.environmentId, currentServerConfig)
          .catch(() => {})
      }
      resolveReady(helloPayload)
    }

    // 3. Session Revoked
    if (frame.type === 'session_revoked') {
      finishWithFailure(
        new ConnectionBlockedError({
          reason: 'authentication',
          detail: `${prepared.label} revoked this device's session.`,
          hop: 'server',
          via,
          failureCause: 'session_revoked',
        }),
      )
      return
    }

    // 4. Discovery updates
    if (frame.type === 'discovery_updated' && Array.isArray(frame.directEndpoints)) {
      for (const listener of endpointListeners) {
        listener(frame.directEndpoints as ReportedDirectEndpoint[])
      }
    }

    // Generic streams count received chunks. Shell progress is confirmed only
    // by the controller after identity, sequence and snapshot checks.
    if (frame._tag === 'Chunk') {
      const id = frame.streamId ?? frame.requestId
      if (typeof id === 'string' || typeof id === 'number') {
        const streamId = String(id)
        const count = ackTracker.recordInboundChunk('chunk:' + streamId)
        if (count) sendRaw(JSON.stringify({ type: 'ack', _tag: 'Ack', streamId, count }))
      }
    }

    if (
      frame.type === 'shell_snapshot' ||
      frame.type === 'shell_events' ||
      frame.type === 'shell_changes'
    ) {
      const snap = isRecord(frame.snapshot) ? frame.snapshot : undefined
      const baseSeq =
        typeof frame.throughSequence === 'number'
          ? frame.throughSequence
          : typeof frame.sequence === 'number'
            ? frame.sequence
            : typeof snap?.snapshotSequence === 'number'
              ? snap.snapshotSequence
              : typeof snap?.sequence === 'number'
                ? snap.sequence
                : undefined
      if (baseSeq !== undefined) {
        shellBootstrapSequence = baseSeq
      }
    }

    for (const listener of frameListeners) {
      listener(frame)
    }
  }

  socket.onmessage = (event) => {
    if (closed || typeof event.data !== 'string') return
    let parsed: unknown
    try {
      parsed = JSON.parse(event.data)
    } catch {
      return
    }
    if (!isRecord(parsed) || (typeof parsed.type !== 'string' && typeof parsed._tag !== 'string')) return
    inboundFrames += 1
    awaitingReply = pendingProbes.size > 0
    // Traffic can postpone the first idle probe, but never acknowledge it.
    if (!idleProbeId) pingController.recordInbound()

    // Reassemble multi-part frames when server chunks large payloads
    if (parsed._tag === 'FramePart' && typeof parsed.partId === 'string') {
      const partId = parsed.partId
      const now = monoNow()
      pruneExpiredPartBuffers(now)

      if (droppedPartIds.has(partId)) {
        if (parsed.final === true) droppedPartIds.delete(partId)
        schedulePartCleanup()
        return
      }

      const chunk = typeof parsed.chunk === 'string' ? parsed.chunk : ''
      const chunkBytes = measureFramePartBytes(chunk)
      const existing = partBuffers.get(partId)
      const nextEntryBytes = (existing?.bytes ?? 0) + chunkBytes

      if (nextEntryBytes > maxTotalFramePartBytes) {
        deletePartBuffer(partId, parsed.final !== true)
        schedulePartCleanup()
        return
      }

      if (parsed.final === true) {
        const chunks = existing ? existing.chunks : []
        if (existing) deletePartBuffer(partId, false)
        if (chunk) chunks.push(chunk)
        schedulePartCleanup()
        try {
          const joined: unknown = JSON.parse(chunks.join(''))
          if (isRecord(joined)) handleDecodedFrame(joined)
        } catch {
          // Drop malformed reassembled frame
        }
        return
      }

      // Evict oldest incomplete assemblies when exceeding concurrent count or total byte budget.
      while (!existing && partBuffers.size >= maxConcurrentFrameParts) {
        const oldestKey = partBuffers.keys().next().value
        if (oldestKey === undefined) break
        deletePartBuffer(oldestKey, true)
      }
      while (totalPartBufferBytes + chunkBytes > maxTotalFramePartBytes && partBuffers.size > 0) {
        let evicted = false
        for (const candidateKey of partBuffers.keys()) {
          if (candidateKey === partId) continue
          deletePartBuffer(candidateKey, true)
          evicted = true
          break
        }
        if (!evicted) break
      }
      if (totalPartBufferBytes + chunkBytes > maxTotalFramePartBytes) {
        deletePartBuffer(partId, true)
        schedulePartCleanup()
        return
      }

      if (existing) {
        // Refresh insertion order so recently active assemblies are evicted last.
        partBuffers.delete(partId)
        if (chunk) existing.chunks.push(chunk)
        existing.bytes += chunkBytes
        existing.updatedAtMs = now
        partBuffers.set(partId, existing)
      } else {
        partBuffers.set(partId, {
          chunks: chunk ? [chunk] : [],
          bytes: chunkBytes,
          updatedAtMs: now,
        })
      }
      totalPartBufferBytes += chunkBytes
      schedulePartCleanup()
      return
    }

    handleDecodedFrame(parsed)
  }

  socket.onerror = () => {
    // Wait for `onclose` which carries the status code
  }

  socket.onclose = (event) => {
    if (closed) return
    if (event.code === 1008) {
      finishWithFailure(
        new ConnectionBlockedError({
          reason: 'authentication',
          detail: event.reason || `${prepared.label} rejected WebSocket session.`,
          hop: 'server',
          via,
          failureCause: 'session_revoked',
        }),
      )
      return
    }
    if (prepared.tlsFingerprint && prepared.dpopBaseUrl) {
      auth.invalidatePinnedTlsProxy(
        prepared.dpopBaseUrl,
        prepared.tlsFingerprint,
        prepared.pinnedTlsProxyId,
      )
    }
    finishWithFailure(
      new ConnectionTransientError({
        reason: pingTimedOut ? 'timeout' : 'transport',
        detail: !opened
          ? `${prepared.label} could not establish a WebSocket connection.`
          : pingTimedOut
            ? `${prepared.label} stopped responding.`
            : `${prepared.label} disconnected.`,
        hop: via === 'relay' ? 'tunnel' : 'server',
        via,
      }),
    )
  }

  interface ManagedRequestSignal {
    readonly signal: AbortSignal
    readonly didTimeout: () => boolean
    readonly didSessionAbort: () => boolean
    readonly didCallerAbort: () => boolean
    readonly abortError: () => Error
    readonly dispose: () => void
  }

  function createRequestSignal(
    callerSignal?: AbortSignal,
    ignoreSessionAbort = false,
  ): ManagedRequestSignal {
    const controller = new AbortController()
    let timedOut = false
    let sessionAborted = false
    let callerAborted = false
    let timer: ReturnType<typeof setTimeout> | null = null

    const abortError = (): Error => {
      if (timedOut) {
        return new ConnectionTransientError({
          reason: 'timeout',
          detail: '请求目标设备超时。',
          hop: via === 'relay' ? 'tunnel' : 'server',
          via,
        })
      }
      return new DOMException('连接已关闭或请求已取消。', 'AbortError')
    }

    const onCallerAbort = () => {
      if (controller.signal.aborted) return
      callerAborted = true
      controller.abort(new DOMException('连接已关闭或请求已取消。', 'AbortError'))
    }
    const onSessionAbort = () => {
      if (controller.signal.aborted) return
      sessionAborted = true
      controller.abort(new DOMException('连接已关闭或请求已取消。', 'AbortError'))
    }

    if (callerSignal?.aborted) {
      onCallerAbort()
    } else if (!ignoreSessionAbort && (closed || sessionAbort.signal.aborted)) {
      onSessionAbort()
    } else {
      callerSignal?.addEventListener('abort', onCallerAbort, { once: true })
      if (!ignoreSessionAbort) {
        sessionAbort.signal.addEventListener('abort', onSessionAbort, { once: true })
      }
      if (rpcTimeoutMs > 0 && Number.isFinite(rpcTimeoutMs)) {
        timer = setTimeout(() => {
          timer = null
          if (controller.signal.aborted) return
          timedOut = true
          controller.abort(new DOMException('Request timed out', 'TimeoutError'))
        }, rpcTimeoutMs)
      }
    }

    return {
      signal: controller.signal,
      didTimeout: () => timedOut,
      didSessionAbort: () => sessionAborted,
      didCallerAbort: () => callerAborted,
      abortError,
      dispose: () => {
        if (timer !== null) {
          clearTimeout(timer)
          timer = null
        }
        callerSignal?.removeEventListener('abort', onCallerAbort)
        if (!ignoreSessionAbort) {
          sessionAbort.signal.removeEventListener('abort', onSessionAbort)
        }
      },
    }
  }

  function raceWithAbort<T>(promise: Promise<T>, reqSignal: ManagedRequestSignal): Promise<T> {
    if (reqSignal.signal.aborted) {
      void promise.catch(() => {})
      return Promise.reject(reqSignal.abortError())
    }
    return new Promise<T>((resolve, reject) => {
      const onAbort = () => {
        void promise.catch(() => {})
        reject(reqSignal.abortError())
      }
      reqSignal.signal.addEventListener('abort', onAbort, { once: true })
      promise.then(
        (value) => {
          reqSignal.signal.removeEventListener('abort', onAbort)
          resolve(value)
        },
        (error) => {
          reqSignal.signal.removeEventListener('abort', onAbort)
          reject(error)
        },
      )
    })
  }

  async function refreshCurrentHttpAuth(
    staleAuth: PreparedHttpAuthorization,
    rejectedAccessToken?: string,
  ): Promise<PreparedHttpAuthorization | null> {
    if (currentHttpAuth !== staleAuth) return currentHttpAuth
    if (!options.refreshHttpAuthorization) return null
    if (!authRefreshInFlight) {
      const flight = options
        .refreshHttpAuthorization(rejectedAccessToken, sessionAbort.signal)
        .then((nextAuth) => {
          if (!closed) {
            currentHttpAuth = nextAuth
            if (!readySettled) sessionTier = deriveFallbackSessionTier(nextAuth)
          }
          return nextAuth
        })
        .catch((err) => {
          if (!closed && !sessionAbort.signal.aborted) {
            finishWithFailure(isConnectionAttemptError(err) ? err : transportFailure())
          }
          throw err
        })
        .finally(() => {
          if (authRefreshInFlight === flight) authRefreshInFlight = null
        })
      authRefreshInFlight = flight
    }
    return authRefreshInFlight
  }

  async function fetchAuthorizedInternal(
    path: string,
    init: RequestInit,
    reqSignal: ManagedRequestSignal,
    state?: { dispatched: boolean },
    ignoreSessionAbort = false,
  ): Promise<{ readonly response: Response; readonly usedAuth: PreparedHttpAuthorization }> {
    const url = path.startsWith('http://') || path.startsWith('https://')
      ? path
      : joinBaseUrlPath(prepared.httpBaseUrl, path)
    const base = new URL(prepared.httpBaseUrl)
    const endpoint = new URL(url)
    const prefix = base.pathname.replace(/\/+$/, '')
    if (endpoint.origin !== base.origin || (prefix && endpoint.pathname !== prefix && !endpoint.pathname.startsWith(prefix + '/'))) {
      throw new Error('请求地址与设备连接不匹配。')
    }
    const method = (init.method ?? 'GET').toUpperCase()
    const checkRequest = () => {
      if ((!ignoreSessionAbort && closed) || reqSignal.signal.aborted) throw reqSignal.abortError()
    }
    checkRequest()
    let authorization = currentHttpAuth
    if (
      options.refreshHttpAuthorization &&
      authorization.kind === 'Dpop' &&
      authorization.expiresAtEpochMs <= wallNow() + 5_000
    ) {
      const refreshed = await raceWithAbort(refreshCurrentHttpAuth(authorization), reqSignal)
      if (refreshed) authorization = refreshed
      checkRequest()
    }
    const relativeSuffix = endpoint.pathname.slice(prefix.length) || '/'
    const dpopUrl = prepared.dpopBaseUrl
      ? joinBaseUrlPath(prepared.dpopBaseUrl, relativeSuffix)
      : url
    const authHeaders = await auth.buildAuthorizedHttpHeaders(dpopUrl, method, authorization)
    checkRequest()
    const headers = new Headers(init.headers)
    for (const [k, v] of Object.entries(authHeaders)) {
      headers.set(k, v)
    }
    try {
      if (state) state.dispatched = true
      const response = await raceWithAbort(
        fetchFn(url, {
          ...init,
          method,
          headers,
          signal: reqSignal.signal,
          redirect: 'error',
          ...(authorization.kind === 'SameOriginCookie' ? { credentials: 'same-origin' } : {}),
        }),
        reqSignal,
      )
      return { response, usedAuth: authorization }
    } catch (error) {
      if (reqSignal.didTimeout()) {
        if (prepared.tlsFingerprint && prepared.dpopBaseUrl) {
          auth.invalidatePinnedTlsProxy(
            prepared.dpopBaseUrl,
            prepared.tlsFingerprint,
            prepared.pinnedTlsProxyId,
          )
        }
        throw reqSignal.abortError()
      }
      if (!reqSignal.didCallerAbort() && !reqSignal.didSessionAbort() && isNetworkFailure(error)) {
        if (prepared.tlsFingerprint && prepared.dpopBaseUrl) {
          auth.invalidatePinnedTlsProxy(
            prepared.dpopBaseUrl,
            prepared.tlsFingerprint,
            prepared.pinnedTlsProxyId,
          )
        }
        throw transportFailure()
      }
      throw error
    }
  }

  async function fetchAuthorized(path: string, init: AuthorizedFetchInit = {}): Promise<Response> {
    const { surviveSessionClose = false, ...fetchInit } = init
    const reqSignal = createRequestSignal(fetchInit.signal ?? undefined, surviveSessionClose)
    try {
      const { response: res, usedAuth } = await fetchAuthorizedInternal(
        path,
        fetchInit,
        reqSignal,
        undefined,
        surviveSessionClose,
      )
      if (res.status === 401 && !surviveSessionClose && options.refreshHttpAuthorization) {
        const rejectedToken = usedAuth.kind === 'Dpop' ? usedAuth.accessToken : undefined
        const refreshed = await raceWithAbort(
          refreshCurrentHttpAuth(usedAuth, rejectedToken),
          reqSignal,
        ).catch(() => null)
        if (refreshed && refreshed !== usedAuth && !closed && !reqSignal.signal.aborted) {
          return (await fetchAuthorizedInternal(path, fetchInit, reqSignal)).response
        }
      }
      return res
    } finally {
      reqSignal.dispose()
    }
  }

  function isNetworkFailure(error: unknown) {
    return (error instanceof TypeError && !(error instanceof InvalidRpcResultError))
      || (error instanceof DOMException && (error.name === 'NetworkError' || error.name === 'TimeoutError'))
  }

  function transportFailure(httpStatus?: number) {
    return new ConnectionTransientError({
      reason: 'transport', detail: '暂时无法连接到目标设备。', hop: 'server', via, httpStatus,
    })
  }

  async function requestRpc<T>(
    payload: string,
    signal?: AbortSignal,
    commandId?: string,
    checkingReceipt = false,
    retriedAfterAuthRefresh = false,
  ): Promise<T> {
    let requestAuth = currentHttpAuth
    const headers: Record<string, string> = { 'Content-Type': 'application/json' }
    if (commandId) headers['X-Kivio-Command-Id'] = commandId
    const reqSignal = createRequestSignal(signal)
    const dispatchState = { dispatched: false }
    let res: Response | undefined
    try {
      try {
        const dispatched = await fetchAuthorizedInternal(
          '/api/v1/rpc',
          { method: 'POST', headers, body: payload },
          reqSignal,
          dispatchState,
        )
        res = dispatched.response
        requestAuth = dispatched.usedAuth
        if (res.ok) {
          const result = await raceWithAbort(readRpcResult(res), reqSignal)
          if (!commandId && !checkingReceipt && closed) throw new DOMException('Connection closed', 'AbortError')
          return result as T
        }
      } catch (error) {
        if (checkingReceipt && !signal?.aborted) throw new UnconfirmedCommandError()
        // A response stream can also disconnect after successful headers.
        if (!commandId && res?.ok && !signal?.aborted && isNetworkFailure(error)) throw transportFailure()
        const sessionAbortedInFlightWrite =
          Boolean(commandId) && dispatchState.dispatched && reqSignal.didSessionAbort() && !signal?.aborted
        if (
          !sessionAbortedInFlightWrite &&
          (!commandId || signal?.aborted || (error instanceof DOMException && error.name === 'AbortError' && !res))
        ) {
          throw error
        }
        // A dropped body, timed-out write, or session teardown mid-write is ambiguous.
        res = undefined
      }
    } finally {
      reqSignal.dispose()
    }
    if (commandId && (!res || res.status >= 500 || res.status === 408)) {
      if (prepared.descriptor?.capabilities.commandStatusLookup !== true || closed) {
        throw new UnconfirmedCommandError()
      }
      // The lookup envelope can never execute the original operation, including
      // when this route now reaches a server with an older protocol.
      const lookup = JSON.stringify({ cmd: 'kivio_command_status', args: JSON.parse(payload) })
      return requestRpc<T>(lookup, signal, undefined, true)
    }
    if (!res) throw new Error('无法连接到目标设备')
    if (!commandId && !checkingReceipt && !signal?.aborted && [408, 502, 503, 504].includes(res.status)) {
      throw transportFailure(res.status)
    }
    if (
      res.status === 401 &&
      !checkingReceipt &&
      !retriedAfterAuthRefresh &&
      options.refreshHttpAuthorization
    ) {
      if (requestAuth !== currentHttpAuth && !closed) {
        return requestRpc<T>(payload, signal, commandId, checkingReceipt, true)
      }
      const rejectedToken = requestAuth.kind === 'Dpop' ? requestAuth.accessToken : undefined
      const refreshed = await refreshCurrentHttpAuth(requestAuth, rejectedToken)
      if (refreshed && refreshed !== requestAuth && !closed) {
        return requestRpc<T>(payload, signal, commandId, checkingReceipt, true)
      }
    }
    const errData: unknown = await res.json().catch(() => null)
    const policy = res.status === 403 ? parseRemotePolicyError(errData) : null
    const detail = isRecord(errData) && 'error' in errData ? errData.error : `RPC HTTP ${res.status}`
    // An earlier token may have expired during in-place renewal. Its delayed
    // 401 must not tear down the socket using the replacement credential.
    if (res.status === 401 && requestAuth === currentHttpAuth) {
      finishWithFailure(
        new ConnectionBlockedError({
          reason: 'authentication',
          detail: typeof detail === 'string' ? detail : 'Unauthorized',
          httpStatus: 401,
          hop: 'server',
          via,
        }),
      )
    }
    // Only the host's explicit rejection or reconciliation response can
    // resolve this ambiguity. A failed status request says nothing about the write.
    if (checkingReceipt && !((res.status === 400 || res.status === 409) && isRecord(errData) && 'error' in errData)) {
      throw new UnconfirmedCommandError()
    }
    if ((commandId || checkingReceipt) && res.status === 409) {
      throw new UnconfirmedCommandError(typeof detail === 'string' ? detail : undefined)
    }
    if (policy) {
      throw new RemoteHttpError(res.status, detail, policy)
    }
    const error = detail instanceof Error ? detail : new Error(typeof detail === 'string' ? detail : JSON.stringify(detail))
    throw Object.assign(error, { status: res.status })
  }

  return {
    prepared,
    ready,
    closed: closedPromise,
    getInboundFrames: () => inboundFrames,
    isAwaitingReply: () => awaitingReply,
    getSessionTier: () => sessionTier,
    getServerConfig: () => currentServerConfig,
    updateHttpAuthorization(nextAuth) {
      currentHttpAuth = nextAuth
      if (!readySettled) sessionTier = deriveFallbackSessionTier(nextAuth)
    },
    probe(signal?: AbortSignal): Promise<void> {
      if (signal?.aborted) return Promise.reject(new DOMException('Aborted', 'AbortError'))
      if (closed) {
        return Promise.reject(
          new ConnectionTransientError({
            reason: 'transport',
            detail: 'Socket already closed.',
            hop: via === 'relay' ? 'tunnel' : 'server',
            via,
          }),
        )
      }
      const id = `probe-${++probeCounter}`
      const requestedAtMs = wallNow()
      return new Promise<void>((resolve, reject) => {
        const onAbort = () => {
          pendingProbes.delete(id)
          awaitingReply = pendingProbes.size > 0
          reject(new DOMException('Aborted', 'AbortError'))
        }
        signal?.addEventListener('abort', onAbort, { once: true })
        pendingProbes.set(id, {
          requestedAtMs,
          resolve: () => {
            signal?.removeEventListener('abort', onAbort)
            resolve()
          },
          reject: (err) => {
            signal?.removeEventListener('abort', onAbort)
            reject(err)
          },
        })
        awaitingReply = true
        sendRaw(
          JSON.stringify({ _tag: 'ServerProbe', type: 'probe', id, probeId: id, ts: requestedAtMs }),
        )
      })
    },
    sendFrame(frame) {
      if (frame.type === 'subscribe_shell' || frame.type === 'unsubscribe_shell') {
        ackTracker.clearStream('shell')
        shellBootstrapSequence = undefined
        lastAppliedSequence = undefined
        // Opening sessions pipeline their subscription before the socket is open.
        // Keep only the last requested subscription, never queue arbitrary writes.
        if (!closed && socket.readyState === 0) {
          openingSubscription = frame.type === 'subscribe_shell' ? JSON.stringify(frame) : undefined
          return
        }
      }
      if (frame.type === 'shell_ack' && typeof frame.sequence === 'number') {
        // The host window counts sequences relative to the server's bootstrap cursor, including batched replay.
        const referenceSequence = lastAppliedSequence ?? shellBootstrapSequence
        const advanced =
          referenceSequence === undefined
            ? 1
            : Math.max(1, frame.sequence - referenceSequence)
        lastAppliedSequence = frame.sequence
        const count = ackTracker.recordInboundChunk('shell', advanced)
        if (count) sendRaw(JSON.stringify({ ...frame, streamId: 'shell', count }))
        return
      }
      awaitingReply = true
      sendRaw(JSON.stringify(frame))
    },
    subscribeFrames(listener) {
      frameListeners.add(listener)
      return () => {
        frameListeners.delete(listener)
      }
    },
    onEndpointsReported(listener) {
      endpointListeners.add(listener)
      return () => {
        endpointListeners.delete(listener)
      }
    },
    async invokeRpc<T = unknown>(
      cmd: string,
      args: Record<string, unknown> = {},
      rpcOptions?: { readonly commandId?: string; readonly signal?: AbortSignal },
    ): Promise<T> {
      const commandId = rpcOptions?.commandId
      // Receipt-bearing commands have their own delivery/lookup semantics.
      const caller = rpcOptions?.signal
      if (commandId) return requestRpc<T>(JSON.stringify({ cmd, args, commandId }), caller, commandId)
      if (closed || caller?.aborted) throw new DOMException('Aborted', 'AbortError')
      const read = new AbortController()
      const signal = read.signal
      const abort = () => read.abort()
      activeReads.add(read)
      caller?.addEventListener('abort', abort, { once: true })
      const queued = via === 'relay' && backgroundReads.has(cmd)
      let admitted = false
      try {
        if (queued) await takeSlot(cmd, signal)
        else running++
        admitted = true
        return await requestRpc<T>(JSON.stringify({ cmd, args, commandId }), signal, commandId)
      } finally {
        caller?.removeEventListener('abort', abort)
        activeReads.delete(read)
        if (admitted) {
          running--
          if (queued) background--
          if (!closed) for (const start of waiting) start()
        }
      }
    },
    fetchAuthorized,
    close() {
      finishWithFailure(new ConnectionTransientError({
        reason: 'transport',
        detail: 'Session closed by client.',
        hop: 'server',
        via,
      }), true)
    },
  }
}
