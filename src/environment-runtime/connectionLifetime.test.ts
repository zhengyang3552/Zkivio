import { createMemoryCredentialVault } from './clientStore'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { EnvironmentAuthorizationService } from './authorization'
import { connectOverRoutes, createConnectionDriver, type ConnectionDriver, type EnvironmentConnectionLease } from './driver'
import { ConnectionTransientError, type ConnectionRoute, type PreparedConnection } from './model'
import { entryWithRoutes } from './routes'
import type { WebSocketLike } from './session'
import { EnvironmentSupervisor } from './supervisor'

const identity = { environmentId: 'host', label: 'Host' }
const direct = {
  target: { ...identity, kind: 'Direct', connectionId: 'lan' },
  profile: {
    ...identity, kind: 'DirectProfile', connectionId: 'lan',
    httpBaseUrl: 'https://studio.local', wsBaseUrl: 'wss://studio.local',
  },
} as const
const relay = { target: { ...identity, kind: 'KivioLink' }, profile: null } as const
const entry = { ...direct, enabled: true, alternateRoutes: [relay] }

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((done) => { resolve = done })
  return { promise, resolve }
}

function lease(route: ConnectionRoute = relay) {
  const closure = deferred<ConnectionTransientError>()
  const prepared: PreparedConnection = {
    ...identity, target: route.target, httpBaseUrl: 'https://studio.local',
    socketUrl: 'wss://studio.local/ws/v1', httpAuthorization: { kind: 'SameOriginCookie' },
  }
  const result: EnvironmentConnectionLease = {
    prepared, refusedRouteIds: [], cleanup: vi.fn(),
    session: {
      prepared, ready: Promise.resolve({ protocolVersion: 1, environmentId: 'host' }),
      closed: closure.promise, getInboundFrames: () => 1, isAwaitingReply: () => false,
      updateHttpAuthorization: vi.fn(), probe: vi.fn(async () => {}), sendFrame: vi.fn(),
      subscribeFrames: () => () => {}, onEndpointsReported: () => () => {},
      invokeRpc: vi.fn(), fetchAuthorized: vi.fn(), close: vi.fn(),
    },
  }
  return { ...result, drop: () => closure.resolve(new ConnectionTransientError({ reason: 'network', detail: 'gone' })) }
}

function socketDriver() {
  const auth = new EnvironmentAuthorizationService({ vault: createMemoryCredentialVault() })
  vi.spyOn(auth, 'authorizeDirectDpop').mockResolvedValue({
    ...identity, httpBaseUrl: 'https://studio.local', socketUrl: 'wss://studio.local/ws/v1',
    descriptor: { ...identity, platform: { os: 'macos', arch: 'arm64' }, serverVersion: '1', protocolVersion: 1, capabilities: {} },
    httpAuthorization: { kind: 'SameOriginCookie' },
  })
  const socket: WebSocketLike = {
    readyState: 0, onopen: null, onmessage: null, onclose: null, onerror: null,
    send: vi.fn(), close: vi.fn(),
  }
  return { socket, driver: createConnectionDriver({ auth, createWebSocket: () => socket }) }
}

describe('environment connection lifetime', () => {
  beforeEach(() => { vi.useFakeTimers() })
  afterEach(() => { vi.useRealTimers() })

  it('keeps environment metadata when removing an alternate route', () => {
    const flags = { pinned: true, serverUpdateRequired: true, alwaysOn: false }
    expect(entryWithRoutes({ ...entry, ...flags }, [relay])).toEqual({ ...relay, enabled: true, ...flags })
  })

  it('never probes or dials a fallback saved for another environment', async () => {
    const other = { ...relay, target: { ...relay.target, environmentId: 'other' } }
    const checkRoute = vi.fn(async () => 'answered' as const)
    const connectRoute = vi.fn(async (route: ConnectionRoute) => {
      if (route.target === direct.target) throw new Error('offline')
      return lease(route)
    })
    await expect(connectOverRoutes({
      entry: { ...entry, alternateRoutes: [other] }, checkRoute, connectRoute,
    })).rejects.toThrow('offline')
    expect(checkRoute).not.toHaveBeenCalled()
    expect(connectRoute).toHaveBeenCalledOnce()
  })

  it('releases the actual opening socket immediately when going offline before hello', async () => {
    const { driver, socket } = socketDriver()
    const host = new EnvironmentSupervisor({ entry: { ...direct, enabled: true }, driver })
    await vi.advanceTimersByTimeAsync(0)
    expect(host.getOpeningSession()).not.toBeNull()
    host.setNetworkStatus('offline')
    expect(socket.close).toHaveBeenCalledOnce()
    expect(host.getOpeningSession()).toBeNull()
    expect(host.getPrepared()).toBeNull()
    await vi.advanceTimersByTimeAsync(30_000)
    expect(host.getState().phase).toBe('offline')
    host.dispose()
  })

  it('leaves synchronizing when a socket never opens or sends hello', async () => {
    const { driver, socket } = socketDriver()
    const host = new EnvironmentSupervisor({ entry: { ...direct, enabled: true }, driver })
    await vi.advanceTimersByTimeAsync(15_001)
    expect(socket.close).toHaveBeenCalledOnce()
    expect(host.getState()).toMatchObject({ phase: 'backoff', lastFailure: { reason: 'timeout' } })
    expect(host.getPrepared()).toBeNull()
    host.dispose()
  })

  it('cancels mobile replacement work and lets a new session probe immediately', async () => {
    const live = lease()
    const next = lease()
    const pending = deferred<EnvironmentConnectionLease>()
    vi.mocked(live.session.probe).mockReturnValue(new Promise(() => {}))
    const connect = vi.fn<ConnectionDriver['connect']>()
      .mockResolvedValueOnce(live).mockReturnValueOnce(pending.promise).mockResolvedValue(next)
    const host = new EnvironmentSupervisor({ entry, driver: {
      connect, preflight: async () => 'silent', checkHost: async () => 'answered',
    } })
    await vi.advanceTimersByTimeAsync(0)
    const resuming = host.wakeup('application-active-probe')
    await vi.advanceTimersByTimeAsync(1_499)
    expect(connect).toHaveBeenCalledOnce()
    await vi.advanceTimersByTimeAsync(1)
    expect(connect).toHaveBeenCalledTimes(2)
    host.disconnect()
    expect(connect.mock.calls[1]![2]?.aborted).toBe(true)
    host.connect()
    await vi.advanceTimersByTimeAsync(0)
    const late = lease()
    pending.resolve(late)
    await Promise.all([resuming, host.wakeup('application-active-probe')])
    expect(next.session.probe).toHaveBeenCalledOnce()
    expect(host.getSession()).toBe(next.session)
    expect(late.cleanup).toHaveBeenCalledOnce()
    host.dispose()
    expect(vi.getTimerCount()).toBe(0)
  })

  it('does not report connected after the last active socket dies offline', async () => {
    const live = lease()
    const next = lease()
    const connect = vi.fn<ConnectionDriver['connect']>().mockResolvedValueOnce(live).mockResolvedValue(next)
    const host = new EnvironmentSupervisor({ entry, driver: {
      connect, preflight: async () => 'silent', checkHost: async () => 'silent',
    } })
    await vi.advanceTimersByTimeAsync(0)
    host.setNetworkStatus('offline')
    live.drop()
    await vi.advanceTimersByTimeAsync(60_000)
    expect(host.getState()).toMatchObject({ phase: 'offline', activeRouteId: null })
    expect(connect).toHaveBeenCalledOnce()
    host.setNetworkStatus('online')
    await vi.advanceTimersByTimeAsync(0)
    expect(host.getSession()).toBe(next.session)
    host.dispose()
  })

  it.each(['opening', 'connected'])('releases a removed route while %s and reconnects with remaining routes', async (phase) => {
    const directLease = lease(direct)
    const relayLease = lease()
    const opening = deferred<EnvironmentConnectionLease>()
    const connect = vi.fn<ConnectionDriver['connect']>()
      .mockReturnValueOnce(phase === 'opening' ? opening.promise : Promise.resolve(directLease))
      .mockResolvedValue(relayLease)
    const host = new EnvironmentSupervisor({ entry, driver: {
      connect, preflight: async () => 'silent', checkHost: async () => 'answered',
    } })
    await vi.advanceTimersByTimeAsync(0)
    host.updateEntry({ ...relay, enabled: true })
    if (phase === 'opening') expect(connect.mock.calls[0]![2]?.aborted).toBe(true)
    opening.resolve(directLease)
    await vi.advanceTimersByTimeAsync(0)
    expect(directLease.cleanup).toHaveBeenCalledOnce()
    expect(host.getSession()).toBe(relayLease.session)
    expect(connect).toHaveBeenLastCalledWith({ ...relay, enabled: true }, expect.any(Function), expect.any(AbortSignal))
    host.dispose()
  })

  it('a late upgrade cannot install a route removed during its dial', async () => {
    const live = lease()
    const upgrade = deferred<EnvironmentConnectionLease>()
    const connect = vi.fn<ConnectionDriver['connect']>().mockResolvedValueOnce(live).mockReturnValue(upgrade.promise)
    const host = new EnvironmentSupervisor({ entry, driver: {
      connect, preflight: async () => 'ready', checkHost: async () => 'silent',
    } })
    await vi.advanceTimersByTimeAsync(0)
    const switching = host.checkBetterRoutes()
    await vi.advanceTimersByTimeAsync(0)
    expect(connect).toHaveBeenCalledTimes(2)
    host.updateEntry({ ...relay, enabled: true })
    const obsolete = lease(direct)
    upgrade.resolve(obsolete)
    await switching
    expect(host.getSession()).toBe(live.session)
    expect(obsolete.cleanup).toHaveBeenCalledOnce()
    expect(connect.mock.calls[1]![2]?.aborted).toBe(true)
    host.dispose()
  })

  it('releases preflight ownership when offline, without replacing the still-live socket', async () => {
    const live = lease()
    const slow = deferred<'ready'>()
    const preflight = vi.fn<ConnectionDriver['preflight']>().mockReturnValueOnce(slow.promise).mockResolvedValue('silent')
    const connect = vi.fn<ConnectionDriver['connect']>().mockResolvedValue(live)
    const host = new EnvironmentSupervisor({ entry, driver: {
      connect, preflight, checkHost: async () => 'silent',
    } })
    await vi.advanceTimersByTimeAsync(0)
    const checking = host.checkBetterRoutes()
    host.setNetworkStatus('offline')
    await vi.advanceTimersByTimeAsync(60_000)
    expect(preflight.mock.calls[0]![2]?.aborted).toBe(true)
    expect(preflight).toHaveBeenCalledOnce()
    host.setNetworkStatus('online')
    expect(preflight).toHaveBeenCalledTimes(2)
    slow.resolve('ready')
    await checking
    expect(connect).toHaveBeenCalledOnce()
    expect(host.getSession()).toBe(live.session)
    host.dispose()
  })

  it('never marks a portable laptop as quietOffline while awaiting device approval', async () => {
    const { ConnectionTransientError } = await import('./model')
    const connect = vi.fn<ConnectionDriver['connect']>().mockRejectedValue(
      new ConnectionTransientError({
        reason: 'approval-pending',
        detail: 'Approve this device',
        verificationCode: 'ABCD-EFGH',
        hop: 'server',
        via: 'relay',
        failureCause: 'approval_pending',
      }),
    )
    const host = new EnvironmentSupervisor({
      entry: { ...relay, enabled: true, alwaysOn: false },
      hasOtherAvailableEnvironments: () => true,
      driver: {
        connect,
        preflight: async () => 'silent',
        checkHost: async () => 'silent',
      },
    })
    await vi.advanceTimersByTimeAsync(0)
    expect(host.getState().phase).toBe('backoff')
    expect(host.getState().quietOffline).toBe(false)
    expect(host.getState().lastFailure?.reason).toBe('approval-pending')

    // On the 4s approval retry tick, quietOffline must remain false during connecting too
    const nextAttempt = deferred<EnvironmentConnectionLease>()
    connect.mockReturnValueOnce(nextAttempt.promise)
    await vi.advanceTimersByTimeAsync(4_000)
    expect(host.getState().phase).toBe('connecting')
    expect(host.getState().quietOffline).toBe(false)
    host.dispose()
  })
})
