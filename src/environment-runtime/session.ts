import { InvalidRpcResultError, readRpcResult, UnconfirmedCommandError, type ReportedDirectEndpoint } from '../api/environmentContracts'
import type { EnvironmentAuthorizationService } from './authorization'
import { recordServerClock } from './clock'
import { joinBaseUrlPath } from './hostClassification'
import {
  ConnectionBlockedError,
  ConnectionTransientError,
  type ConnectionAttemptError,
  type PreparedConnection,
  type PreparedHttpAuthorization,
} from './model'

export const DEFAULT_SOCKET_ACK_WINDOW = 16
export const DEFAULT_PING_INTERVAL_MS = 5_000
export const DEFAULT_PING_TIMEOUT_MS = 15_000
export const CLIENT_PING_FRAME = '{"_tag":"Ping"}'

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

export interface EnvironmentRpcSession {
  readonly prepared: PreparedConnection
  readonly ready: Promise<SessionHelloPayload>
  readonly closed: Promise<ConnectionAttemptError>
  getInboundFrames(): number
  isAwaitingReply(): boolean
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
  fetchAuthorized(path: string, init?: RequestInit): Promise<Response>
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
  readonly monotonicNow?: () => number
  readonly wallNow?: () => number
}

export function openEnvironmentRpcSession(options: OpenRpcSessionOptions): EnvironmentRpcSession {
  const { prepared, auth } = options
  const via: 'relay' | 'direct' = prepared.target.kind === 'KivioLink' ? 'relay' : 'direct'
  const wsFactory: WebSocketFactory =
    options.createWebSocket ?? ((url: string) => new WebSocket(url) as unknown as WebSocketLike)
  const fetchFn = options.fetchImpl ?? ((input, init) => fetch(input, init))
  const wallNow = options.wallNow ?? (() => Date.now())

  let currentHttpAuth = prepared.httpAuthorization
  let inboundFrames = 0
  let awaitingReply = false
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
  let lastAppliedSequence: number | undefined
  let openingSubscription: string | undefined

  const frameListeners = new Set<(frame: Record<string, unknown>) => void>()
  const endpointListeners = new Set<(endpoints: ReadonlyArray<ReportedDirectEndpoint>) => void>()
  const pendingProbes = new Map<
    string,
    { readonly requestedAtMs: number; readonly resolve: () => void; readonly reject: (err: Error) => void }
  >()
  const partBuffers = new Map<string, string[]>()
  const ackTracker = new SlidingWindowAckTracker(prepared.descriptor?.capabilities.wsAckWindow)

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
    for (const read of activeReads) read.abort()
    activeReads.clear()
    pingController.stop()
    openingSubscription = undefined
    ackTracker.clearAll()
    partBuffers.clear()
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
        ackTracker.setWindowSize(frame.ackWindow)
      }
      const directEndpoints = Array.isArray(frame.directEndpoints)
        ? (frame.directEndpoints as ReportedDirectEndpoint[])
        : undefined
      if (directEndpoints && directEndpoints.length > 0) {
        for (const listener of endpointListeners) listener(directEndpoints)
      }
      resolveReady({
        protocolVersion: typeof frame.protocolVersion === 'number' ? frame.protocolVersion : 1,
        sessionId: typeof frame.sessionId === 'string' ? frame.sessionId : undefined,
        environmentId: reportedEnvId ?? prepared.environmentId,
        serverTimeMs,
        directEndpoints,
        ...(frame.workspaceWatch === true ? { workspaceWatch: true } : {}),
        ackWindow: typeof frame.ackWindow === 'number' ? frame.ackWindow : undefined,
      })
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
      const buf = partBuffers.get(parsed.partId) ?? []
      if (typeof parsed.chunk === 'string') buf.push(parsed.chunk)
      if (parsed.final === true) {
        partBuffers.delete(parsed.partId)
        try {
          const joined: unknown = JSON.parse(buf.join(''))
          if (isRecord(joined)) handleDecodedFrame(joined)
        } catch {
          // Drop malformed reassembled frame
        }
      } else {
        partBuffers.set(parsed.partId, buf)
      }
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

  async function fetchAuthorized(path: string, init: RequestInit = {}): Promise<Response> {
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
    const authorization = currentHttpAuth
    const checkRequest = () => {
      if (closed || init.signal?.aborted) throw new DOMException('连接已关闭或请求已取消。', 'AbortError')
    }
    checkRequest()
    const authHeaders = await auth.buildAuthorizedHttpHeaders(url, method, authorization)
    checkRequest()
    const headers = new Headers(init.headers)
    for (const [k, v] of Object.entries(authHeaders)) {
      headers.set(k, v)
    }
    try {
      return await fetchFn(url, {
        ...init,
        method,
        headers,
        redirect: 'error',
        ...(authorization.kind === 'SameOriginCookie' ? { credentials: 'same-origin' } : {}),
      })
    } catch (error) {
      if (!init.signal?.aborted && isNetworkFailure(error)) throw transportFailure()
      throw error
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
  ): Promise<T> {
    const requestAuth = currentHttpAuth
    const headers: Record<string, string> = { 'Content-Type': 'application/json' }
    if (commandId) headers['X-Kivio-Command-Id'] = commandId
    let res: Response | undefined
    try {
      res = await fetchAuthorized('/api/v1/rpc', { method: 'POST', headers, body: payload, signal })
      if (res.ok) {
        const result = await readRpcResult(res)
        if (!commandId && !checkingReceipt && closed) throw new DOMException('Connection closed', 'AbortError')
        return result as T
      }
    } catch (error) {
      if (checkingReceipt && !signal?.aborted) throw new UnconfirmedCommandError()
      // A response stream can also disconnect after successful headers.
      if (!commandId && res?.ok && !signal?.aborted && isNetworkFailure(error)) throw transportFailure()
      if (!commandId || signal?.aborted || (error instanceof DOMException && error.name === 'AbortError' && !res)) throw error
      // A dropped body is just as ambiguous as a dropped response header.
      res = undefined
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
    const errData: unknown = await res.json().catch(() => null)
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
    const error = detail instanceof Error ? detail : new Error(typeof detail === 'string' ? detail : JSON.stringify(detail))
    throw Object.assign(error, { status: res.status })
  }

  return {
    prepared,
    ready,
    closed: closedPromise,
    getInboundFrames: () => inboundFrames,
    isAwaitingReply: () => awaitingReply,
    updateHttpAuthorization(nextAuth) {
      currentHttpAuth = nextAuth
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
        lastAppliedSequence = undefined
        // Opening sessions pipeline their subscription before the socket is open.
        // Keep only the last requested subscription, never queue arbitrary writes.
        if (!closed && socket.readyState === 0) {
          openingSubscription = frame.type === 'subscribe_shell' ? JSON.stringify(frame) : undefined
          return
        }
      }
      if (frame.type === 'shell_ack' && typeof frame.sequence === 'number') {
        // The host window counts sequences, including batched replay.
        const advanced = lastAppliedSequence === undefined ? 1 : Math.max(1, frame.sequence - lastAppliedSequence)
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
