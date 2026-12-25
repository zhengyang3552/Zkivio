import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { EnvironmentAuthorizationService } from './authorization'
import { createMemoryCredentialVault } from './clientStore'
import type { ConnectionDriver, EnvironmentConnectionLease } from './driver'
import type { PreparedConnection } from './model'
import { openEnvironmentRpcSession, type WebSocketLike } from './session'
import { BACKOFF_RESET_AFTER_MS, EnvironmentSupervisor } from './supervisor'

const host = { environmentId: 'studio', label: 'Studio' }
const relay = { target: { ...host, kind: 'KivioLink' }, profile: null, enabled: true } as const
const lan = {
  target: { ...host, kind: 'Direct', connectionId: 'lan' },
  profile: {
    ...host, kind: 'DirectProfile', connectionId: 'lan',
    httpBaseUrl: 'https://studio.local', wsBaseUrl: 'wss://studio.local',
  },
  enabled: true,
} as const

function connected(fetchImpl: typeof fetch = vi.fn()) {
  const socket: WebSocketLike = {
    readyState: 1, onopen: null, onmessage: null, onclose: null, onerror: null,
    send: vi.fn(), close: vi.fn(),
  }
  const prepared: PreparedConnection = {
    ...host, target: relay.target, httpBaseUrl: 'https://relay.test/t/studio',
    socketUrl: 'wss://relay.test/t/studio/ws/v1',
    httpAuthorization: { kind: 'Bearer', token: 'before' },
    descriptor: {
      ...host, serverVersion: 'test', platform: { os: 'linux', arch: 'x64' },
      capabilities: { commandStatusLookup: true },
    },
  }
  const session = openEnvironmentRpcSession({
    prepared, auth: new EnvironmentAuthorizationService({ vault: createMemoryCredentialVault() }),
    createWebSocket: () => socket, fetchImpl,
  })
  socket.onopen?.({})
  socket.onmessage?.({ data: JSON.stringify({ type: 'hello', ...host }) })
  const lease: EnvironmentConnectionLease = {
    prepared, session, cleanup: vi.fn(() => session.close()), refusedRouteIds: [],
  }
  return { ...lease, socket }
}

describe('network recovery and route selection', () => {
  beforeEach(() => { vi.useFakeTimers() })
  afterEach(() => { vi.useRealTimers() })

  it('races a replacement after going online even if the frozen relay socket never fires close', async () => {
    const old = connected()
    const replacement = connected()
    const connect = vi.fn<ConnectionDriver['connect']>().mockResolvedValueOnce(old).mockResolvedValue(replacement)
    const supervisor = new EnvironmentSupervisor({ entry: relay, driver: {
      connect, checkHost: async () => 'answered', preflight: async () => 'silent',
    } })
    try {
      await vi.advanceTimersByTimeAsync(0)
      const changes = vi.fn()
      supervisor.subscribeSession(changes)
      supervisor.setNetworkStatus('offline')
      supervisor.setNetworkStatus('online')
      await vi.advanceTimersByTimeAsync(200)
      expect(supervisor.getSession()).toBe(replacement.session)
      expect(changes).toHaveBeenCalledOnce()
      expect(changes).toHaveBeenCalledWith(replacement.session)
      expect(old.cleanup).toHaveBeenCalledOnce()
    } finally {
      supervisor.dispose()
      replacement.cleanup()
    }
    expect(vi.getTimerCount()).toBe(0)
  })

  it('preserves a healthy connection when an attempted LAN upgrade falls back to the same relay', async () => {
    const live = connected()
    const fallback = connected()
    const connect = vi.fn<ConnectionDriver['connect']>().mockResolvedValueOnce(live).mockResolvedValue(fallback)
    const supervisor = new EnvironmentSupervisor({ entry: { ...lan, alternateRoutes: [relay] }, driver: {
      connect, checkHost: async () => 'answered', preflight: async () => 'ready',
    } })
    try {
      await vi.advanceTimersByTimeAsync(0)
      const changes = vi.fn()
      supervisor.subscribeSession(changes)
      await supervisor.checkBetterRoutes()
      expect(supervisor.getSession()).toBe(live.session)
      expect(changes).not.toHaveBeenCalled()
      expect(fallback.cleanup).toHaveBeenCalledOnce()
      expect(live.cleanup).not.toHaveBeenCalled()
      await supervisor.checkBetterRoutes()
      expect(connect).toHaveBeenCalledTimes(2)
    } finally {
      supervisor.dispose()
    }
  })

  it.each([0, BACKOFF_RESET_AFTER_MS])('limits repeated hello/drop cycles after %i ms of uptime', async uptime => {
    let now = 0
    const connect = vi.fn<ConnectionDriver['connect']>(async () => connected())
    const supervisor = new EnvironmentSupervisor({ entry: relay, now: () => now, random: () => 0, driver: {
      connect, checkHost: async () => 'answered', preflight: async () => 'silent',
    } })
    try {
      await vi.advanceTimersByTimeAsync(0)
      now += uptime
      supervisor.getSession()!.close()
      await vi.advanceTimersByTimeAsync(0)
      expect(connect).toHaveBeenCalledTimes(2)
      supervisor.getSession()!.close()
      await vi.advanceTimersByTimeAsync(100)
      expect(supervisor.getState().phase).toBe('backoff')
      expect(connect).toHaveBeenCalledTimes(2)
      supervisor.retryNow()
      await vi.advanceTimersByTimeAsync(0)
      expect(supervisor.getState().phase).toBe('connected')
      expect(connect).toHaveBeenCalledTimes(3)
    } finally {
      supervisor.dispose()
    }
  })
})

describe('interrupted RPC', () => {
  it('preserves a host reconciliation result after the original response was lost', async () => {
    const detail = '消息已保存，请在原对话确认执行状态，勿重复发送。'
    const live = connected(async (_url, init) => {
      if (JSON.parse(String(init?.body)).cmd === 'kivio_command_status') {
        return Response.json({ error: detail }, { status: 409 })
      }
      throw new TypeError('fetch failed')
    })
    try {
      await expect(live.session.invokeRpc('chat_send_message', {}, { commandId: 'send-1' }))
        .rejects.toThrow(detail)
    } finally {
      live.cleanup()
    }
  })

  it('retires a connection on 401 for its current credential', async () => {
    const live = connected(async () => Response.json({ error: 'expired' }, { status: 401 }))
    try {
      await expect(live.session.invokeRpc('get_settings')).rejects.toThrow('expired')
      await expect(live.session.closed).resolves.toMatchObject({ reason: 'authentication' })
      expect(live.socket.close).toHaveBeenCalledOnce()
    } finally {
      live.cleanup()
    }
  })

  it.each(['network', 'gateway', 'invalid body'])('marks a lost receipt lookup as unconfirmed after %s', async failure => {
    const requests: string[] = []
    const live = connected(async (_url, init) => {
      requests.push(JSON.parse(String(init?.body)).cmd)
      if (requests.length === 1 || failure === 'network') throw new TypeError('fetch failed')
      return new Response('proxy', { status: failure === 'gateway' ? 502 : 200 })
    })
    try {
      await expect(live.session.invokeRpc('chat_send_message', {}, { commandId: 'send-1' }))
        .rejects.toThrow('待确认')
      expect(requests).toEqual(['chat_send_message', 'kivio_command_status'])
    } finally {
      live.cleanup()
    }
  })

  it('does not retire the renewed connection when an earlier request finally returns 401', async () => {
    const live = connected(async (_url, init) => {
      if (new Headers(init?.headers).get('Authorization') === 'Bearer before') {
        live.session.updateHttpAuthorization({ kind: 'Bearer', token: 'after' })
        return Response.json({ error: 'expired' }, { status: 401 })
      }
      return Response.json({ value: 'new' })
    })
    try {
      await expect(live.session.invokeRpc('get_settings')).rejects.toThrow('expired')
      await expect(live.session.invokeRpc('get_settings')).resolves.toEqual({ value: 'new' })
      expect(live.socket.close).not.toHaveBeenCalled()
    } finally {
      live.cleanup()
    }
  })
})
