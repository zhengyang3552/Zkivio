import { createMemoryCredentialVault } from './clientStore'
import { invokeEnvironmentRpc, RemoteHttpError, type EditorSessionSource } from '../api/remoteBridge'
import { selectEnvironmentView } from '../api/environmentView'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { EnvironmentAuthorizationService } from './authorization'
import {
  getServerClockOffset,
  observeServerTime,
  recordServerClock,
  resetServerClocksForTest,
  toServerClock,
} from './clock'
import type { ConnectionDriver, EnvironmentConnectionLease, RouteCheck, RoutePreflight } from './driver'
import {
  deriveFallbackSessionTier,
  hasFullDeviceAccess,
  type ConnectionCatalogEntry,
  type PreparedConnection,
  type PreparedHttpAuthorization,
} from './model'
import {
  CLIENT_PING_FRAME,
  DEFAULT_RPC_TIMEOUT_MS,
  FRAME_PART_ASSEMBLY_TTL_MS,
  IdleOnlyClientPingController,
  MAX_CONCURRENT_FRAME_PARTS,
  MAX_TOTAL_FRAME_PART_BYTES,
  openEnvironmentRpcSession,
  SlidingWindowAckTracker,
  type EnvironmentRpcSession,
  type WebSocketLike,
} from './session'
import { EnvironmentSupervisor } from './supervisor'

class MockWebSocket implements WebSocketLike {
  readyState = 0
  onopen: ((ev: unknown) => void) | null = null
  onmessage: ((ev: { readonly data: unknown }) => void) | null = null
  onclose: ((ev: { readonly code?: number; readonly reason?: string }) => void) | null = null
  onerror: ((ev: unknown) => void) | null = null
  readonly sent: string[] = []

  open(): void {
    this.readyState = 1
    this.onopen?.({})
  }

  receive(frame: unknown): void {
    this.onmessage?.({ data: typeof frame === 'string' ? frame : JSON.stringify(frame) })
  }

  send(data: string): void {
    this.sent.push(data)
  }

  close(code = 1000, reason = ''): void {
    this.readyState = 3
    this.onclose?.({ code, reason })
  }
}

describe('Freeze-Safe Idle Pings, Sliding-Window ACK, Server Clock & 3-Way Mobile Resume Race', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    resetServerClocksForTest()
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('IdleOnlyClientPingController NEVER kills a socket after a frozen background timer before sending a Ping', () => {
    let monoNow = 0
    let pingsSent = 0
    let timedOut = 0

    const controller = new IdleOnlyClientPingController({
      pingIntervalMs: 5_000,
      pingTimeoutMs: 15_000,
      now: () => monoNow,
      sendPing: () => {
        pingsSent += 1
      },
      onPingTimeout: () => {
        timedOut += 1
      },
    })

    controller.start()

    // Simulate mobile app suspension freezing JS timers for 10 full minutes (600,000ms)
    monoNow = 600_000
    controller.tick()

    // Must send a Ping first, NEVER immediately time out!
    expect(pingsSent).toBe(1)
    expect(timedOut).toBe(0)

    // If server replies within probeReplyWindowMs (5,000ms), socket stays alive and resets ping state
    monoNow = 602_000
    controller.recordInbound()
    monoNow = 606_000
    controller.tick()
    expect(timedOut).toBe(0)

    // Now if another Ping is sent at 607_000 and NO reply arrives past timeout window:
    monoNow = 607_500
    controller.tick()
    expect(pingsSent).toBe(2)
    monoNow = 625_000
    controller.tick()
    expect(timedOut).toBe(1)
    controller.stop()
  })

  it('SlidingWindowAckTracker batches stream chunk ACKs up to server window (capped at 16)', () => {
    const tracker = new SlidingWindowAckTracker(32)
    expect(tracker.getWindowSize()).toBe(16)

    for (let i = 1; i <= 15; i += 1) {
      expect(tracker.recordInboundChunk('shell-1')).toBe(0)
    }
    expect(tracker.recordInboundChunk('shell-1')).toBe(16)
    expect(tracker.recordInboundChunk('shell-1')).toBe(0)
  })

  it('calibrates RTT-compensated per-environment server clock and reassembles multi-part WS frames', async () => {
    recordServerClock('env-clock', {
      requestedAtMs: 1_000,
      receivedAtMs: 1_200, // clamped to [1000, 1200] -> 5100 - 1200 = +3900
      serverTimeMs: 5_100,
    })
    expect(getServerClockOffset('env-clock')).toBe(3_900)
    expect(toServerClock('env-clock', 2_000)).toBe(5_900)

    observeServerTime('env-clock', 12_500, 2_500)
    expect(getServerClockOffset('env-clock')).toBe(10_000)

    const mockWs = new MockWebSocket()
    const auth = new EnvironmentAuthorizationService({
      vault: createMemoryCredentialVault(),
    })
    const prepared: PreparedConnection = {
      environmentId: 'env-ws',
      label: 'WS Host',
      target: { kind: 'Direct', environmentId: 'env-ws', label: 'WS Host', connectionId: 'c1' },
      httpBaseUrl: 'https://host.example.com',
      socketUrl: 'wss://host.example.com/ws/v1',
      httpAuthorization: { kind: 'Bearer', token: 'tok-1' },
    }

    const receivedFrames: Array<Record<string, unknown>> = []
    const session = openEnvironmentRpcSession({
      prepared,
      auth,
      createWebSocket: () => mockWs,
    })
    session.subscribeFrames((f) => receivedFrames.push(f))

    session.sendFrame({ type: 'subscribe_shell', resumeFrom: 5 })
    session.sendFrame({ type: 'subscribe_shell', resumeFrom: 10 })
    expect(mockWs.sent).toEqual([])
    mockWs.open()
    expect(mockWs.sent.map(s => JSON.parse(s))).toEqual([{ type: 'subscribe_shell', resumeFrom: 10 }])
    mockWs.receive({
      type: 'hello',
      protocolVersion: 1,
      environmentId: 'env-ws',
      ackWindow: 4,
      workspaceWatch: true,
    })
    const hello = await session.ready
    expect(hello.workspaceWatch).toBe(true)
    expect(hello.environmentId).toBe('env-ws')
    receivedFrames.length = 0

    // Multi-part frame reassembly (`partId` + `chunk` + `final`)
    const fullJson = JSON.stringify({ type: 'shell_event', kind: 'cursor', sequence: 42 })
    mockWs.receive({ _tag: 'FramePart', partId: 'f-1', chunk: fullJson.slice(0, 18), final: false })
    expect(receivedFrames).toHaveLength(0)
    mockWs.receive({ _tag: 'FramePart', partId: 'f-1', chunk: fullJson.slice(18), final: true })
    expect(receivedFrames).toEqual([{ type: 'shell_event', kind: 'cursor', sequence: 42 }])

    // Client probe resolves on Pong
    const probePromise = session.probe()
    const lastSent = JSON.parse(mockWs.sent[mockWs.sent.length - 1]!) as { probeId?: string }
    expect(CLIENT_PING_FRAME).toContain('Ping')
    mockWs.receive({ _tag: 'Pong', probeId: lastSent.probeId })
    await probePromise
    session.close()
  })

  it('3-way mobile resume race: 0ms live probe win increments confirmedResumes and cancels 150ms replacement dial', async () => {
    const entry: ConnectionCatalogEntry = {
      target: { kind: 'Direct', environmentId: 'env-mobile', label: 'Studio', connectionId: 'c1' },
      profile: {
        kind: 'DirectProfile',
        connectionId: 'c1',
        environmentId: 'env-mobile',
        label: 'Studio',
        httpBaseUrl: 'https://studio.ts.net',
        wsBaseUrl: 'wss://studio.ts.net',
      },
      enabled: true,
    }

    const prepared: PreparedConnection = {
      environmentId: 'env-mobile',
      label: 'Studio',
      target: entry.target,
      httpBaseUrl: 'https://studio.ts.net',
      socketUrl: 'wss://studio.ts.net/ws/v1',
      httpAuthorization: { kind: 'Bearer', token: 'tok' },
    }

    let probeDelayMs = 30
    let connectCalls = 0

    const makeSession = (delayGetter: () => number): EnvironmentRpcSession => ({
      prepared,
      ready: Promise.resolve({ protocolVersion: 1, environmentId: 'env-mobile' }),
      closed: new Promise(() => {}),
      getInboundFrames: () => 10,
      isAwaitingReply: () => false,
      updateHttpAuthorization: vi.fn(),
      probe: vi.fn(
        () =>
          new Promise<void>((resolve) => {
            setTimeout(resolve, delayGetter())
          }),
      ),
      sendFrame: vi.fn(),
      subscribeFrames: () => () => {},
      onEndpointsReported: () => () => {},
      invokeRpc: vi.fn(async () => ({}) as never),
      fetchAuthorized: vi.fn(async () => new Response('{}', { status: 200 })),
      close: vi.fn(),
    })

    const liveSession = makeSession(() => probeDelayMs)
    const replacementSession = makeSession(() => 10)

    const driver: ConnectionDriver = {
      connect: vi.fn(async (_e, reportProgress): Promise<EnvironmentConnectionLease> => {
        connectCalls += 1
        const chosenSession = connectCalls === 1 ? liveSession : replacementSession
        reportProgress({ stage: 'opening', prepared, session: chosenSession })
        return {
          prepared,
          session: chosenSession,
          cleanup: vi.fn(),
          refusedRouteIds: [],
        }
      }),
      preflight: vi.fn(async (): Promise<RoutePreflight> => 'ready'),
      checkHost: vi.fn(async (): Promise<RouteCheck> => 'answered'),
    }

    const supervisor = new EnvironmentSupervisor({ entry, driver })
    await vi.advanceTimersByTimeAsync(5)
    expect(supervisor.getSession()).toBe(liveSession)
    expect(connectCalls).toBe(1)

    // Case A: Live socket responds in 30ms (< 150ms replacement head-start) -> zero replacement dial!
    const wakeupFast = supervisor.wakeup('application-active-probe')
    await vi.advanceTimersByTimeAsync(40)
    await wakeupFast
    expect(connectCalls).toBe(1)
    expect(supervisor.getSession()).toBe(liveSession)
    expect(supervisor.getState().confirmedResumes).toBe(1)

    // Case B: Half-open TCP socket hangs after sleep (probe takes 10s), replacement dials at 150ms and swaps cleanly with zero flicker!
    probeDelayMs = 10_000
    const wakeupFrozen = supervisor.wakeup('application-active-probe')
    await vi.advanceTimersByTimeAsync(200)
    await wakeupFrozen
    expect(connectCalls).toBe(2)
    expect(supervisor.getSession()).toBe(replacementSession)
    expect(supervisor.getState().phase).toBe('connected')

    supervisor.dispose()
  })
})

describe('mutation receipt recovery', () => {
  function connect(fetchImpl: typeof fetch, lookup: boolean, ws = new MockWebSocket(), handshake = true, relay = false) {
    const session = openEnvironmentRpcSession({
      prepared: {
        environmentId: 'env-receipts',
        label: 'Host',
        target: relay ? { kind: 'KivioLink', environmentId: 'env-receipts', label: 'Host' }
          : { kind: 'Direct', environmentId: 'env-receipts', label: 'Host', connectionId: 'c1' },
        httpBaseUrl: 'https://host.example.com',
        socketUrl: 'wss://host.example.com/ws/v1',
        httpAuthorization: { kind: 'Bearer', token: 'tok-1' },
        descriptor: {
          environmentId: 'env-receipts',
          label: 'Host',
          serverVersion: 'test',
          platform: { os: 'linux', arch: 'x64' },
          capabilities: lookup ? { commandStatusLookup: true } : { commandReceipts: true },
        },
      },
      auth: new EnvironmentAuthorizationService({ vault: createMemoryCredentialVault() }),
      createWebSocket: () => ws,
      fetchImpl,
      monotonicNow: () => Date.now(),
    })
    ws.open()
    if (handshake) ws.receive({ type: 'hello', protocolVersion: 1, environmentId: 'env-receipts' })
    return session
  }

  it('keeps interactive reads ahead of queued background work and discards a cancelled catalog', async () => {
    const commands: string[] = []
    const finish: Array<() => void> = []
    const session = connect(async (_, init) => {
      commands.push(JSON.parse(String(init?.body)).cmd)
      return new Promise<Response>(resolve => finish.push(() => resolve(Response.json({}))))
    }, true, new MockWebSocket(), true, true)
    const controller = new AbortController()
    const pending = ['chat_skills_list', 'chat_get_assistants', 'bots_get_snapshot', 'get_model_database'].map(cmd =>
      session.invokeRpc(cmd, {}, { signal: controller.signal }).catch(e => e))
    const directory = session.invokeRpc('dock_fs_list')
    try {
      await vi.waitFor(() => expect(commands).toContain('dock_fs_list'))
      expect(commands).toHaveLength(3)
      controller.abort()
      finish.forEach(resolve => resolve())
      await directory
      expect((await Promise.all(pending))[3]).toMatchObject({ name: 'AbortError' })
      expect(commands).not.toContain('get_model_database')
    } finally { session.close() }
  })

  it('requires the outstanding idle probe response even if stale acknowledgements and events arrive', async () => {
    vi.useFakeTimers()
    const ws = new MockWebSocket()
    const session = connect(vi.fn(), false, ws)
    try {
      await vi.advanceTimersByTimeAsync(5_000)
      const first = JSON.parse(ws.sent.at(-1)!)
      expect(first._tag).toBe('ServerProbe')
      ws.receive({ type: 'probe_ack', probeId: first.probeId })
      await vi.advanceTimersByTimeAsync(5_000)
      const second = JSON.parse(ws.sent.at(-1)!)
      expect(second.probeId).not.toBe(first.probeId)
      for (let n = 0; n < 3; n++) {
        ws.receive({ type: 'probe_ack', probeId: first.probeId })
        ws.receive({ type: 'shell_event', sequence: n })
        ws.receive('malformed')
        await vi.advanceTimersByTimeAsync(4_000)
      }
      expect(ws.readyState).toBe(3)
      await expect(session.closed).resolves.toMatchObject({ reason: 'timeout' })
    } finally {
      session.close()
      vi.useRealTimers()
    }
  })

  it('starts a fresh probe when an unanswered ping timer resumes after sleep', async () => {
    vi.useFakeTimers()
    const ws = new MockWebSocket()
    const session = connect(vi.fn(), false, ws)
    try {
      await vi.advanceTimersByTimeAsync(5_000)
      const first = JSON.parse(ws.sent.at(-1)!)
      vi.setSystemTime(Date.now() + 120_000)
      await vi.advanceTimersByTimeAsync(5_000)
      const next = JSON.parse(ws.sent.at(-1)!)
      expect(ws.readyState).toBe(1)
      expect(next.probeId).not.toBe(first.probeId)
      ws.receive({ type: 'probe_ack', probeId: next.probeId })
      await vi.advanceTimersByTimeAsync(6_000)
      expect(ws.readyState).toBe(1)
    } finally {
      session.close()
      vi.useRealTimers()
    }
  })

  it('gives a busy relay one bounded extra ping window, then cancels outstanding reads', async () => {
    vi.useFakeTimers()
    let signal: AbortSignal | null | undefined
    let finish!: (response: Response) => void
    const ws = new MockWebSocket()
    const session = connect(async (_, init) => {
      signal = init?.signal
      return new Promise<Response>(resolve => { finish = resolve })
    }, true, ws, true, true)
    try {
      const result = session.invokeRpc('dock_fs_list', {}).catch(error => error)
      await vi.advanceTimersByTimeAsync(17_000)
      expect(ws.sent.length).toBeGreaterThan(1)
      expect(signal?.aborted).toBe(false)
      await vi.advanceTimersByTimeAsync(16_000)
      expect(signal?.aborted).toBe(true)
      finish(Response.json({ entries: [] }))
      expect(await result).toMatchObject({ name: 'AbortError' })
    } finally {
      session.close()
      vi.useRealTimers()
    }
  })

  it.each(['offline', 'body', 408, 502, 503, 504] as const)('identifies interrupted window reads (%s)', async failure => {
    const session = connect(async () => {
      if (failure === 'offline') throw new TypeError('Load failed')
      if (failure === 'body') {
        const response = Response.json({})
        response.json = async () => { throw new TypeError('Network connection lost') }
        return response
      }
      return Response.json({}, { status: failure })
    }, true)
    try {
      await expect(session.invokeRpc('chat_get_conversation_window', {}))
        .rejects.toMatchObject({ _tag: 'ConnectionTransientError', reason: 'transport' })
    } finally { session.close() }
  })

  it('preserves the rejection status for an out-of-scope file root', async () => {
    const session = connect(async () => Response.json({ error: 'Unavailable' }, { status: 403 }), true)
    try {
      await expect(session.invokeRpc('dock_fs_list')).rejects.toMatchObject({ status: 403, message: 'Unavailable' })
    } finally { session.close() }
  })

  it('parses structured 403 policy responses in invokeRpc across all policy error codes', async () => {
    const responses = [
      {
        ok: false,
        code: 'local_only',
        error: 'Desktop physical only',
        message: 'Desktop physical only',
        requiredTier: 'local_physical_only',
      },
      {
        ok: false,
        code: 'local_admin_only',
        error: 'Host admin required',
        message: 'Host admin required',
        requiredTier: 'local_admin_only',
      },
      {
        ok: false,
        code: 'requires_full_device',
        error: 'Requires ES256 DPoP full device',
        message: 'Requires ES256 DPoP full device',
        requiredTier: 'owner_full_device',
      },
      {
        ok: false,
        code: 'policy_denied',
        error: 'Path inside app_data_dir is denied',
        message: 'Path inside app_data_dir is denied',
      },
    ]
    let index = 0
    const session = connect(async () => Response.json(responses[index++]!, { status: 403 }), true)
    try {
      const err1 = await session.invokeRpc('lens_capture').catch(e => e)
      expect(err1).toBeInstanceOf(RemoteHttpError)
      const e1 = err1 as RemoteHttpError
      expect(e1).toMatchObject({ status: 403, code: 'local_only', requiredTier: 'local_physical_only' })
      expect(e1.message).toContain('本机桌面窗口')

      const err2 = await session.invokeRpc('remote_web_create_pairing').catch(e => e)
      expect(err2).toBeInstanceOf(RemoteHttpError)
      const e2 = err2 as RemoteHttpError
      expect(e2).toMatchObject({ status: 403, code: 'local_admin_only', requiredTier: 'local_admin_only' })
      expect(e2.message).toContain('宿主机本机管理端')

      const err3 = await session.invokeRpc('dock_fs_write', {}).catch(e => e)
      expect(err3).toBeInstanceOf(RemoteHttpError)
      const e3 = err3 as RemoteHttpError
      expect(e3).toMatchObject({ status: 403, code: 'requires_full_device', requiredTier: 'owner_full_device' })
      expect(e3.message).toContain('DPoP')

      const err4 = await session.invokeRpc('chat_create_project', {}).catch(e => e)
      expect(err4).toBeInstanceOf(RemoteHttpError)
      const e4 = err4 as RemoteHttpError
      expect(e4).toMatchObject({ status: 403, code: 'policy_denied' })
      expect(e4.requiredTier).toBeUndefined()
      expect(e4.message).toContain('Path inside app_data_dir is denied')
    } finally { session.close() }
  })

  it('propagates sessionTier from WS hello and falls back safely from connection auth kind', async () => {
    expect(deriveFallbackSessionTier({ kind: 'LocalDaemon' })).toBe('local_admin')
    expect(deriveFallbackSessionTier({ kind: 'SameOriginCookie' })).toBe('session_basic')
    expect(deriveFallbackSessionTier({ kind: 'Dpop', accessToken: 't', expiresAtEpochMs: 1 })).toBe('owner_full_device')
    expect(deriveFallbackSessionTier({ kind: 'Bearer', token: 'b' })).toBe('scoped')
    expect(hasFullDeviceAccess('local_admin')).toBe(true)
    expect(hasFullDeviceAccess('owner_full_device')).toBe(true)
    expect(hasFullDeviceAccess('session_basic')).toBe(false)
    expect(hasFullDeviceAccess('scoped')).toBe(false)

    const openWith = (httpAuthorization: PreparedHttpAuthorization, helloFrame: Record<string, unknown>) => {
      const ws = new MockWebSocket()
      const session = openEnvironmentRpcSession({
        prepared: {
          environmentId: 'env-tier',
          label: 'Tier Host',
          target: { kind: 'Direct', environmentId: 'env-tier', label: 'Tier Host', connectionId: 'c1' },
          httpBaseUrl: 'https://host.example.com',
          socketUrl: 'wss://host.example.com/ws/v1',
          httpAuthorization,
        },
        auth: new EnvironmentAuthorizationService({ vault: createMemoryCredentialVault() }),
        createWebSocket: () => ws,
      })
      ws.open()
      ws.receive(helloFrame)
      return session
    }

    // Explicit hello.sessionTier overrides fallback (e.g. a scoped DPoP token)
    const scopedDpop = openWith(
      { kind: 'Dpop', accessToken: 'tok', expiresAtEpochMs: Date.now() + 60_000 },
      { type: 'hello', protocolVersion: 1, environmentId: 'env-tier', sessionTier: 'scoped' },
    )
    try {
      const hello = await scopedDpop.ready
      expect(hello.sessionTier).toBe('scoped')
      expect(scopedDpop.getSessionTier?.()).toBe('scoped')
    } finally { scopedDpop.close() }

    // Legacy host omitting sessionTier derives safe fallback from auth kind
    const legacyCookie = openWith(
      { kind: 'SameOriginCookie' },
      { type: 'hello', protocolVersion: 1, environmentId: 'env-tier' },
    )
    try {
      const hello = await legacyCookie.ready
      expect(hello.sessionTier).toBe('session_basic')
      expect(legacyCookie.getSessionTier?.()).toBe('session_basic')
    } finally { legacyCookie.close() }

    const legacyDpop = openWith(
      { kind: 'Dpop', accessToken: 'tok', expiresAtEpochMs: Date.now() + 60_000 },
      { type: 'hello', protocolVersion: 1, environmentId: 'env-tier' },
    )
    try {
      const hello = await legacyDpop.ready
      expect(hello.sessionTier).toBe('owner_full_device')
      expect(legacyDpop.getSessionTier?.()).toBe('owner_full_device')
    } finally { legacyDpop.close() }
  })

  it.each([200, 401, 403, 404])('does not retry invalid results or rejected reads (%i)', async status => {
    const session = connect(async () => new Response('invalid', { status }), true)
    try {
      await expect(session.invokeRpc('chat_get_conversation_window', {}))
        .rejects.toThrow(status === 200 ? '无法识别' : 'RPC HTTP ' + status)
    } finally { session.close() }
  })

  it.each([409, 502])('never reports a lost send with lookup HTTP %i as rejected', async status => {
    const requests: string[] = []
    const session = connect(async (_input, init) => {
      requests.push(JSON.parse(String(init?.body)).cmd)
      if (requests.length === 1) throw new TypeError('response lost')
      return Response.json({ error: 'pending' }, { status })
    }, true)
    try {
      await expect(session.invokeRpc('chat_send_message', {}, { commandId: 'one' }))
        .rejects.toMatchObject({ name: 'UnconfirmedCommandError' })
      expect(requests).toEqual(['chat_send_message', 'kivio_command_status'])
    } finally { session.close() }
  })

  it.each(['disconnect', 'truncated', 'gateway', 'proxy-page'])('queries the same command once after %s', async (failure) => {
    const requests: unknown[] = []
    const session = connect(async (_input, init) => {
      requests.push(JSON.parse(String(init?.body)))
      if (requests.length === 1) {
        if (failure === 'disconnect') throw new TypeError('fetch failed')
        if (failure === 'proxy-page') return new Response('<html>Offline</html>', { headers: { 'Content-Type': 'text/html' } })
        if (failure === 'gateway') return new Response('', { status: 502 })
        return new Response('{"id":', { headers: { 'Content-Type': 'application/json' } })
      }
      expect(new Headers(init?.headers).has('X-Kivio-Command-Id')).toBe(false)
      return Response.json({ id: 'created' })
    }, true)
    const request = { cmd: 'chat_create_conversation', args: { folder: 'original' }, commandId: 'one' }
    try {
      await expect(session.invokeRpc(request.cmd, request.args, { commandId: 'one' })).resolves.toEqual({ id: 'created' })
      expect(requests).toEqual([request, { cmd: 'kivio_command_status', args: request }])
    } finally {
      session.close()
    }
  })

  it('never resubmits to an older server when delivery is uncertain', async () => {
    const fetchImpl = vi.fn(async () => { throw new TypeError('network disconnected') })
    const session = connect(fetchImpl, false)
    try {
      await expect(session.invokeRpc('chat_send_message', {}, { commandId: 'msg' })).rejects.toThrow('待确认')
      expect(fetchImpl).toHaveBeenCalledTimes(1)
    } finally {
      session.close()
    }
  })
  it('sends the resume cursor as a query and keeps authenticated calls on the selected host', async () => {
    const fetchImpl = vi.fn(async () => Response.json({}))
    const session = connect(fetchImpl, true)
    try {
      await session.fetchAuthorized('/api/v1/shell?resumeFrom=41')
      expect(fetchImpl).toHaveBeenCalledWith('https://host.example.com/api/v1/shell?resumeFrom=41', expect.anything())
      await expect(session.fetchAuthorized('https://different.invalid/api/v1/shell')).rejects.toThrow()
      expect(fetchImpl).toHaveBeenCalledTimes(1)
    } finally {
      session.close()
    }
  })

  it('lets logout requests with surviveSessionClose finish even when the session closes mid-flight', async () => {
    let finishFetch!: (res: Response) => void
    let seenSignal: AbortSignal | null | undefined
    const fetchImpl = vi.fn((_input: unknown, init?: RequestInit) => {
      seenSignal = init?.signal
      return new Promise<Response>((resolve) => {
        finishFetch = resolve
      })
    })
    const session = connect(fetchImpl, true)
    try {
      const req = session.fetchAuthorized('/api/v1/auth/logout', {
        method: 'POST',
        credentials: 'omit',
        surviveSessionClose: true,
      })
      await vi.waitFor(() => expect(fetchImpl).toHaveBeenCalledTimes(1))
      // Server revokes the session and closes the WebSocket before the HTTP 200 finishes.
      session.close()
      expect(seenSignal?.aborted).toBe(false)
      finishFetch(Response.json({ ok: true }))
      const res = await req
      expect(res.ok).toBe(true)
    } finally {
      session.close()
    }
  })

  it('shares a burst of identical editor reads without merging later reads or writes', async () => {
    const fetchImpl = vi.fn(async () => Response.json({}))
    const session = connect(fetchImpl, true)
    const bound = { ...session, environmentId: 'env-receipts', httpBaseUrl: session.prepared.httpBaseUrl }
    const source: EditorSessionSource = {
      getEditorOwner: () => bound.environmentId, getEditorSession: () => bound,
      waitForEditorSession: vi.fn(), resolveAssetUrl: () => null, subscribeEditorSession: vi.fn(),
    }
    selectEnvironmentView(bound.environmentId, false, session)
    const signal = new AbortController().signal
    const read = (conversationId = 'a') => invokeEnvironmentRpc(source, 'chat_get_conversation_window', { conversationId }, signal)
    const write = () => invokeEnvironmentRpc(source, 'bots_update', { id: 'same' }, signal)
    try {
      await Promise.all([read(), read(), read('b')])
      expect(fetchImpl).toHaveBeenCalledTimes(2)
      await Promise.all([read(), write(), write(), read()])
      expect(fetchImpl).toHaveBeenCalledTimes(6)
    } finally {
      session.close()
      selectEnvironmentView('', true)
    }
  })

  it('does not dispatch after signing if the user switched away and back', async () => {
    const fetchImpl = vi.fn(async () => Response.json({}))
    const session = connect(fetchImpl, true)
    const source: EditorSessionSource = {
      getEditorOwner: () => 'env-receipts',
      getEditorSession: () => ({
        ...session, environmentId: 'env-receipts', httpBaseUrl: session.prepared.httpBaseUrl,
      }),
      waitForEditorSession: vi.fn(),
      resolveAssetUrl: () => null,
      subscribeEditorSession: vi.fn(),
    }
    selectEnvironmentView('env-receipts')
    try {
      const pending = invokeEnvironmentRpc(source, 'bots_update', { id: 'same' }, new AbortController().signal)
      selectEnvironmentView('other')
      selectEnvironmentView('env-receipts')
      await expect(pending).rejects.toMatchObject({ name: 'AbortError' })
      expect(fetchImpl).not.toHaveBeenCalled()
    } finally {
      session.close()
      selectEnvironmentView('', true)
    }
  })

  it('settles handshake and closure once and cannot dispatch through a retired session', async () => {
    const fetchImpl = vi.fn(async () => Response.json({}))
    const session = connect(fetchImpl, true, new MockWebSocket(), false)
    const onClose = vi.fn()
    const onFailure = vi.fn()
    void session.closed.then(onClose)
    void session.ready.catch(onFailure)
    session.close()
    session.close()
    await Promise.resolve()
    expect.soft(onClose).toHaveBeenCalledTimes(1)
    expect.soft(onFailure).toHaveBeenCalledTimes(1)
    await expect(session.invokeRpc('bots_update', {}, { commandId: 'write' })).rejects.toThrow()
    expect(fetchImpl).not.toHaveBeenCalled()
  })

  it('ignores stale probe replies and never confirms a probe with a background ping', async () => {
    const ws = new MockWebSocket()
    const session = connect(vi.fn(), false, ws)
    const canceled = new AbortController()
    canceled.abort()
    const probe = session.probe().then(() => true, () => false)
    const [sent] = ws.sent
    const observed = vi.fn()
    void probe.then(observed)
    ws.receive({ type: 'probe_ack', probeId: 'previous' })
    ws.receive({ type: 'pong' })
    await Promise.resolve()
    await Promise.resolve()
    expect.soft(observed).not.toHaveBeenCalled()
    ws.receive({ type: 'probe_ack', probeId: JSON.parse(sent!).probeId })
    expect(await probe).toBe(true)
    const aborted = session.probe(canceled.signal)
    session.close()
    await expect(aborted).rejects.toMatchObject({ name: 'AbortError' })
    expect(ws.sent).toHaveLength(1)
  })

  it('acknowledges a wakeup only when its event arrives after the ancestor backfill', () => {
    const ws = new MockWebSocket()
    const session = connect(vi.fn(), false, ws)
    try {
      ws.receive({ type: 'shell_ancestor_backfill', sequence: 88, ancestors: [] })
      expect(ws.sent).toEqual([])
      ws.receive({ type: 'shell_event', sequence: 88 })
      expect(ws.sent).toEqual([])
      session.sendFrame({ type: 'shell_ack', sequence: 88 })
      expect(ws.sent.map(s => JSON.parse(s))).toMatchObject([{ type: 'shell_ack', sequence: 88 }])
    } finally {
      session.close()
    }
  })

  it('enforces default RPC timeout on stalled half-open fetches and aborts in-flight idempotent writes immediately on session.close()', async () => {
    vi.useFakeTimers()
    expect(DEFAULT_RPC_TIMEOUT_MS).toBe(30_000)
    let capturedSignal: AbortSignal | null | undefined
    const ws = new MockWebSocket()
    const session = connect(async (_input, init) => {
      capturedSignal = init?.signal
      return new Promise<Response>(() => {})
    }, true, ws)
    try {
      // 1. Read RPC hangs on half-open TCP -> times out at DEFAULT_RPC_TIMEOUT_MS (30s)
      const stalledRead = session.invokeRpc('chat_get_conversations', {}).catch(e => e)
      // Keep WS alive with pongs so pingTimeout does not fire first.
      for (let t = 0; t < 6; t++) {
        await vi.advanceTimersByTimeAsync(5_000)
        const last = ws.sent.at(-1)
        if (last) {
          const parsed = JSON.parse(last) as { probeId?: string }
          if (parsed.probeId) ws.receive({ type: 'probe_ack', probeId: parsed.probeId })
        }
      }
      expect(capturedSignal?.aborted).toBe(true)
      expect(await stalledRead).toMatchObject({ _tag: 'ConnectionTransientError', reason: 'timeout' })

      // 2. Idempotent write RPC hanging on half-open TCP -> immediately aborted by session.close()
      let writeSignal: AbortSignal | null | undefined
      const ws2 = new MockWebSocket()
      const session2 = connect(async (_input, init) => {
        writeSignal = init?.signal
        return new Promise<Response>(() => {})
      }, true, ws2)
      const stalledWrite = session2.invokeRpc('chat_send_message', { text: 'hi' }, { commandId: 'cmd-half-open' }).catch(e => e)
      await vi.waitFor(() => expect(writeSignal).toBeDefined())
      expect(writeSignal?.aborted).toBe(false)
      session2.close()
      expect(writeSignal?.aborted).toBe(true)
      expect(await stalledWrite).toMatchObject({ name: 'UnconfirmedCommandError' })
    } finally {
      session.close()
      vi.useRealTimers()
    }
  })

  it('bounds FramePart buffers by max concurrent partId count (64), total buffered bytes (32 MiB), and assembly TTL', () => {
    vi.useFakeTimers()
    expect(MAX_CONCURRENT_FRAME_PARTS).toBe(64)
    expect(MAX_TOTAL_FRAME_PART_BYTES).toBe(32 * 1024 * 1024)
    expect(FRAME_PART_ASSEMBLY_TTL_MS).toBe(30_000)

    let monoNow = 0
    const ws = new MockWebSocket()
    const received: Array<Record<string, unknown>> = []
    const session = openEnvironmentRpcSession({
      prepared: {
        environmentId: 'env-parts',
        label: 'Parts Host',
        target: { kind: 'Direct', environmentId: 'env-parts', label: 'Parts Host', connectionId: 'c1' },
        httpBaseUrl: 'https://host.example.com',
        socketUrl: 'wss://host.example.com/ws/v1',
        httpAuthorization: { kind: 'Bearer', token: 'tok' },
      },
      auth: new EnvironmentAuthorizationService({ vault: createMemoryCredentialVault() }),
      createWebSocket: () => ws,
      monotonicNow: () => monoNow,
      maxTotalFramePartBytes: 128,
      framePartAssemblyTtlMs: 5_000,
    })
    session.subscribeFrames((frame) => received.push(frame))
    ws.open()
    ws.receive({ type: 'hello', protocolVersion: 1, environmentId: 'env-parts' })
    received.length = 0

    try {
      // 1. Concurrent partId limit (64): 65th incomplete partId evicts part-0 so late part-0 final is dropped,
      //    while part-64 completes cleanly.
      const wsCap = new MockWebSocket()
      const capReceived: Array<Record<string, unknown>> = []
      const capSession = openEnvironmentRpcSession({
        prepared: session.prepared,
        auth: new EnvironmentAuthorizationService({ vault: createMemoryCredentialVault() }),
        createWebSocket: () => wsCap,
        monotonicNow: () => monoNow,
      })
      capSession.subscribeFrames((frame) => capReceived.push(frame))
      wsCap.open()
      wsCap.receive({ type: 'hello', protocolVersion: 1, environmentId: 'env-parts' })
      capReceived.length = 0
      for (let i = 0; i <= MAX_CONCURRENT_FRAME_PARTS; i++) {
        wsCap.receive({ _tag: 'FramePart', partId: `part-${i}`, chunk: `{"type":"shell_event","id":${i}`, final: false })
      }
      wsCap.receive({ _tag: 'FramePart', partId: 'part-0', chunk: '}', final: true })
      wsCap.receive({ _tag: 'FramePart', partId: `part-${MAX_CONCURRENT_FRAME_PARTS}`, chunk: '}', final: true })
      expect(capReceived).toEqual([{ type: 'shell_event', id: MAX_CONCURRENT_FRAME_PARTS }])
      capSession.close()

      // 2. Total buffered bytes cap (128 bytes): oversized single part is dropped, and overflowing total budget evicts oldest.
      ws.receive({ _tag: 'FramePart', partId: 'too-big', chunk: 'x'.repeat(200), final: false })
      ws.receive({ _tag: 'FramePart', partId: 'too-big', chunk: '}', final: true })
      expect(received).toEqual([])

      ws.receive({ _tag: 'FramePart', partId: 'old-bytes', chunk: '{"type":"shell_event","pad":"' + 'a'.repeat(50), final: false })
      ws.receive({ _tag: 'FramePart', partId: 'new-bytes', chunk: '{"type":"shell_event","pad":"' + 'b'.repeat(50), final: false })
      // Adding another 50 bytes to new-bytes stays <= 128 only after evicting old-bytes!
      ws.receive({ _tag: 'FramePart', partId: 'new-bytes', chunk: '","ok":true}', final: true })
      ws.receive({ _tag: 'FramePart', partId: 'old-bytes', chunk: '"}', final: true })
      expect(received).toEqual([{ type: 'shell_event', pad: 'b'.repeat(50), ok: true }])
      received.length = 0

      // 3. TTL cleanup: incomplete part expires after 5_000ms and late final is dropped.
      ws.receive({ _tag: 'FramePart', partId: 'stale-ttl', chunk: '{"type":"shell_event","v":', final: false })
      monoNow += 5_001
      vi.advanceTimersByTime(5_001)
      ws.receive({ _tag: 'FramePart', partId: 'stale-ttl', chunk: '1}', final: true })
      expect(received).toEqual([])
    } finally {
      session.close()
      vi.useRealTimers()
    }
  })

  it('anchors sliding-window shell_ack to shell_snapshot bootstrap sequence so 16-event window never deadlocks', () => {
    const ws = new MockWebSocket()
    const session = openEnvironmentRpcSession({
      prepared: {
        environmentId: 'env-ack',
        label: 'Ack Host',
        target: { kind: 'Direct', environmentId: 'env-ack', label: 'Ack Host', connectionId: 'c-ack' },
        httpBaseUrl: 'https://host.example.com',
        socketUrl: 'wss://host.example.com/ws/v1',
        httpAuthorization: { kind: 'Bearer', token: 'tok' },
      },
      auth: new EnvironmentAuthorizationService({ vault: createMemoryCredentialVault() }),
      createWebSocket: () => ws,
    })
    try {
      ws.open()
      ws.receive({ type: 'hello', protocolVersion: 1, environmentId: 'env-ack', ackWindow: 16 })
      ws.receive({ type: 'shell_snapshot', sequence: 100, snapshot: { snapshotSequence: 100, threads: [], projects: [], sets: [], bots: [] } })

      // Simulate React batching events 101..103 into one effect commit, followed by 104..116:
      for (let seq = 101; seq <= 116; seq += 1) {
        ws.receive({ type: 'shell_event', sequence: seq })
      }
      session.sendFrame({ type: 'shell_ack', sequence: 103 })
      expect(ws.sent).toEqual([])

      // At sequence 116 (116 - 100 === 16 >= ackWindow), shell_ack MUST flush immediately!
      session.sendFrame({ type: 'shell_ack', sequence: 116 })
      expect(ws.sent.map((raw) => JSON.parse(raw))).toEqual([
        { type: 'shell_ack', streamId: 'shell', sequence: 116, count: 16 },
      ])
    } finally {
      session.close()
    }
  })
})
