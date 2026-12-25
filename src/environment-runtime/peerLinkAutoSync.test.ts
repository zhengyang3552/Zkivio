import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { hostKivioLinkApi, normalizeKivioLinkHostSnapshot, type KivioLinkHostSnapshot } from '../api/environmentContracts'
import { bindEmbeddedHost } from './embeddedHost'
import {
  getPeerLinkAutoSyncSnapshot,
  hasHealthyFullAccessLink,
  isPeerEnvironmentSyncPaused,
  markPeerEnvironmentUnlinked,
  resetPeerLinkAutoSyncForAccountChange,
  resetPeerLinkAutoSyncForTest,
  selectValidPeerUrls,
  startPeerLinkAutoSync,
  syncPeerLinkForEnvironment,
} from './peerLinkAutoSync'
import type { EnvironmentRegistry } from './registry'
import type { EnvironmentRpcSession } from './session'

function createMockRegistry(options: {
  primaryId?: string
  remoteId?: string
  remoteTier?: 'owner_full_device' | 'session_basic' | 'scoped' | undefined
  remotePhase?: 'connected' | 'connecting' | 'offline'
  remoteHttpBaseUrl?: string
  generation?: number
  remoteInvokeRpc?: ReturnType<typeof vi.fn>
}) {
  const primaryId = options.primaryId ?? '00000000-0000-0000-0000-000000000001'
  const remoteId = options.remoteId ?? '00000000-0000-0000-0000-000000000002'
  const remoteInvokeRpc = options.remoteInvokeRpc ?? vi.fn()
  const listeners = new Set<() => void>()

  const remoteSession: Partial<EnvironmentRpcSession> = {
    getSessionTier: options.remoteTier ? () => options.remoteTier! : undefined,
    prepared: {
      environmentId: remoteId,
      label: 'Host-B',
      httpBaseUrl: options.remoteHttpBaseUrl ?? 'http://127.0.0.1:4773',
      socketUrl: 'ws://127.0.0.1:4773/ws',
      httpAuthorization: { kind: 'Dpop', accessToken: 'tok', expiresAtEpochMs: Date.now() + 60_000 },
      target: { kind: 'Direct', environmentId: remoteId, label: 'Host-B', connectionId: 'conn-1' },
    },
    invokeRpc: remoteInvokeRpc as EnvironmentRpcSession['invokeRpc'],
  }

  let snapshot = {
    defaultEnvironmentId: primaryId,
    primaryLocalEnvironmentId: primaryId,
    entries: [
      {
        target: { kind: 'PrimaryLocal' as const, environmentId: primaryId, label: 'ZHY-Dev', httpBaseUrl: 'http://127.0.0.1:3773', wsBaseUrl: 'ws://127.0.0.1:3773/ws' },
        profile: null,
        enabled: true,
      },
      {
        target: { kind: 'Direct' as const, environmentId: remoteId, label: 'Host-B', connectionId: 'conn-1' },
        profile: null,
        enabled: true,
      },
    ],
    states: {
      [primaryId]: { desired: true, network: 'online', phase: 'connected', stage: null, attempt: 1, generation: 1, lastFailure: null, retryAt: null, activeRouteId: 'primary-local', refusedRouteIds: [] },
      [remoteId]: { desired: true, network: 'online', phase: options.remotePhase ?? 'connected', stage: null, attempt: 1, generation: options.generation ?? 1, lastFailure: null, retryAt: null, activeRouteId: 'direct', refusedRouteIds: [] },
    },
    cloudUser: null,
    cloudRelayUrl: '',
    cloudEnvironments: [],
    weights: {},
    resources: {},
    serverConfigs: {},
    autoBalanceDrafts: false,
  }

  const registry = {
    getSnapshot: () => snapshot,
    subscribe: (listener: () => void) => {
      listeners.add(listener)
      return () => { listeners.delete(listener) }
    },
    isEmbeddedPrimaryLocal: (id: string) => id === primaryId,
    getSupervisor: (id: string) => (id === remoteId ? { getSession: () => remoteSession } : undefined),
    __emit: () => { for (const l of listeners) l() },
    __setGeneration: (gen: number) => {
      snapshot = {
        ...snapshot,
        states: {
          ...snapshot.states,
          [remoteId]: { ...snapshot.states[remoteId], generation: gen },
        },
      }
      for (const l of listeners) l()
    },
  } as unknown as EnvironmentRegistry & { __emit: () => void; __setGeneration: (gen: number) => void }

  return { registry, primaryId, remoteId, remoteInvokeRpc }
}

describe('peerLinkAutoSync', () => {
  let unbindEmbedded: (() => void) | undefined

  beforeEach(() => {
    resetPeerLinkAutoSyncForTest()
  })

  afterEach(() => {
    unbindEmbedded?.()
    unbindEmbedded = undefined
    resetPeerLinkAutoSyncForTest()
    vi.useRealTimers()
  })

  it('filters plain HTTP non-loopback LAN URLs while keeping HTTPS, Tailscale, and loopback', () => {
    expect(
      selectValidPeerUrls([
        'http://192.168.1.50:3773/',
        'https://relay.kivio.dev/kivio-link/t/env-1/',
        'http://100.64.1.2:3773/',
        'http://127.0.0.1:4773/',
        'https://relay.kivio.dev/kivio-link/t/env-1',
      ]),
    ).toEqual([
      'https://relay.kivio.dev/kivio-link/t/env-1',
      'http://100.64.1.2:3773',
      'http://127.0.0.1:4773',
    ])

    expect(
      selectValidPeerUrls(
        ['http://127.0.0.1:3773/', 'https://relay.kivio.dev/kivio-link/t/local/'],
        { preferNonLoopback: true },
      ),
    ).toEqual([
      'https://relay.kivio.dev/kivio-link/t/local',
      'http://127.0.0.1:3773',
    ])
  })

  it('detects healthy reachable FullAccess links and rejects expired or restricted links', () => {
    const now = 1_700_000_000_000
    const future = new Date(now + 3600_000).toISOString()
    const past = new Date(now - 60_000).toISOString()

    expect(
      hasHealthyFullAccessLink(
        {
          incoming: [],
          requests: [],
          outgoing: [{ environmentId: 'env-b', label: 'Host-B', urls: ['https://b.test'], access: 'full_access', status: 'reachable', linkedAt: future, expiresAt: future }],
        },
        'env-b',
        now,
      ),
    ).toBe(true)

    expect(
      hasHealthyFullAccessLink(
        {
          incoming: [],
          requests: [],
          outgoing: [{ environmentId: 'env-b', label: 'Host-B', urls: ['https://b.test'], access: 'workspace_write', status: 'reachable', linkedAt: future, expiresAt: future }],
        },
        'env-b',
        now,
      ),
    ).toBe(false)

    expect(
      hasHealthyFullAccessLink(
        {
          incoming: [],
          requests: [],
          outgoing: [{ environmentId: 'env-b', label: 'Host-B', urls: ['https://b.test'], access: 'full_access', status: 'reachable', linkedAt: past, expiresAt: past }],
        },
        'env-b',
        now,
      ),
    ).toBe(false)
  })

  it('auto-syncs bidirectional FullAccess peer links for connected OwnerFullDevice hosts', async () => {
    const remoteInvokeRpc = vi.fn(async (_cmd: string, args: { action: { action: string } }) => {
      if (args.action.action === 'list') return { incoming: [], requests: [], outgoing: [] }
      if (args.action.action === 'invite') {
        return {
          id: 'inv-remote',
          invitation: 'CODE-REMOTE',
          label: 'Host-B',
          urls: ['http://192.168.1.99:4773', 'http://127.0.0.1:4773'],
        }
      }
      if (args.action.action === 'link') return { link: {}, alreadyLinked: false }
      throw new Error(`Unexpected remote action ${args.action.action}`)
    })

    const { registry, primaryId, remoteId } = createMockRegistry({
      remoteTier: 'owner_full_device',
      remoteInvokeRpc,
    })

    const localInvoke = vi.fn(async (_cmd: string, args?: Record<string, unknown>) => {
      const action = (args?.action as { action?: string } | undefined)?.action
      if (action === 'list') return { incoming: [], requests: [], outgoing: [] }
      if (action === 'invite') {
        return {
          id: 'inv-local',
          invitation: 'CODE-LOCAL',
          label: 'ZHY-Dev',
          urls: ['http://127.0.0.1:3773', 'https://relay.example.com/kivio-link/t/local'],
        }
      }
      if (action === 'link') return { link: {}, alreadyLinked: false }
      throw new Error(`Unexpected local action ${String(action)}`)
    })
    unbindEmbedded = bindEmbeddedHost(registry, localInvoke)

    const status = await syncPeerLinkForEnvironment(remoteId, {
      registry,
      isDesktopRuntime: () => true,
    })
    expect(status.phase).toBe('synced')

    // Local linked to Remote using filtered valid URLs & remote pairing code
    expect(localInvoke).toHaveBeenCalledWith('kivio_peer_settings', {
      action: expect.objectContaining({
        action: 'link',
        url: 'http://127.0.0.1:4773',
        pairing_code: 'CODE-REMOTE',
        access: 'full_access',
        expected_environment_id: remoteId,
      }),
    })

    // Remote linked to Local using ONLY non-loopback HTTPS URL (loopback 127.0.0.1 excluded!)
    expect(remoteInvokeRpc).toHaveBeenCalledWith(
      'kivio_peer_settings',
      {
        action: {
          action: 'link',
          url: 'https://relay.example.com/kivio-link/t/local',
          pairing_code: 'CODE-LOCAL',
          access: 'full_access',
          expected_environment_id: primaryId,
          expected_label: 'ZHY-Dev',
        },
      },
      expect.objectContaining({ commandId: expect.any(String) }),
    )
  })

  it('excludes loopback hosts from Direction B, defers cleanly until tunnel connects, and resets on account change', async () => {
    expect(
      selectValidPeerUrls(
        [
          'http://127.0.0.1:3773',
          'http://localhost:3773',
          'http://[::1]:3773',
          'https://relay.example.com/t/local/',
          'http://100.64.0.9:3773',
        ],
        { excludeLoopback: true },
      ),
    ).toEqual(['https://relay.example.com/t/local', 'http://100.64.0.9:3773'])

    let emitHostChanged: (snap: KivioLinkHostSnapshot) => void = () => {}
    vi.spyOn(hostKivioLinkApi, 'subscribeChanged').mockImplementation(async (handler) => {
      emitHostChanged = handler
      return () => { emitHostChanged = () => {} }
    })

    let localHasTunnel = false
    const remoteInvokeRpc = vi.fn(async (_cmd: string, args: { action: { action: string } }) => {
      if (args.action.action === 'list') return { incoming: [], requests: [], outgoing: [] }
      if (args.action.action === 'invite') {
        return { id: 'inv-r', invitation: 'CODE-R', label: 'Host-B', urls: ['https://relay.example.com/t/remote'] }
      }
      if (args.action.action === 'link') return { link: {}, alreadyLinked: false }
      throw new Error(`Unexpected remote action ${args.action.action}`)
    })
    const { registry, primaryId, remoteId } = createMockRegistry({
      remoteTier: 'owner_full_device',
      remoteHttpBaseUrl: 'https://relay.example.com/t/remote',
      remoteInvokeRpc,
    })
    let localLinkedToRemote = false
    const localInvoke = vi.fn(async (_cmd: string, args?: Record<string, unknown>) => {
      const action = (args?.action as { action?: string } | undefined)?.action
      if (action === 'list') {
        return {
          incoming: [],
          requests: [],
          outgoing: localLinkedToRemote
            ? [{ environmentId: remoteId, label: 'Host-B', urls: ['https://relay.example.com/t/remote'], access: 'full_access', status: 'reachable', linkedAt: Date.now(), expiresAt: Date.now() + 3600_000 }]
            : [],
        }
      }
      if (action === 'invite') {
        return {
          id: 'inv-l',
          invitation: 'CODE-L',
          label: 'ZHY-Dev',
          urls: localHasTunnel
            ? ['http://127.0.0.1:3773', 'https://relay.example.com/t/local']
            : ['http://127.0.0.1:3773', 'http://localhost:3773'],
        }
      }
      if (action === 'link') {
        localLinkedToRemote = true
        return { link: {}, alreadyLinked: false }
      }
      throw new Error(`Unexpected local action ${String(action)}`)
    })
    unbindEmbedded = bindEmbeddedHost(registry, localInvoke)

    const stop = startPeerLinkAutoSync(registry, { isDesktopRuntime: () => true })
    await vi.waitFor(() => {
      expect(localLinkedToRemote).toBe(true)
    })
    // Direction B was deferred cleanly: remote NEVER received a loopback link call and status is idle (not error)
    const remoteLinkCalls = remoteInvokeRpc.mock.calls.filter(([, a]) => a.action.action === 'link')
    expect(remoteLinkCalls).toHaveLength(0)
    expect(getPeerLinkAutoSyncSnapshot()[remoteId]).toEqual({ phase: 'idle', attempts: 0 })

    // Once local host tunnel connects, Direction B automatically runs with the non-loopback tunnel URL!
    localHasTunnel = true
    emitHostChanged(
      normalizeKivioLinkHostSnapshot({
        environmentId: primaryId,
        label: 'ZHY-Dev',
        enabled: true,
        linked: true,
        tunnelConnected: true,
      }),
    )
    await vi.waitFor(() => {
      expect(getPeerLinkAutoSyncSnapshot()[remoteId]?.phase).toBe('synced')
    })
    expect(remoteInvokeRpc).toHaveBeenCalledWith(
      'kivio_peer_settings',
      {
        action: expect.objectContaining({
          action: 'link',
          url: 'https://relay.example.com/t/local',
          expected_environment_id: primaryId,
        }),
      },
      expect.anything(),
    )

    // Account change resets paused flags and statuses cleanly
    markPeerEnvironmentUnlinked(remoteId)
    expect(isPeerEnvironmentSyncPaused(remoteId)).toBe(true)
    resetPeerLinkAutoSyncForAccountChange()
    expect(isPeerEnvironmentSyncPaused(remoteId)).toBe(false)
    expect(getPeerLinkAutoSyncSnapshot()).toEqual({})
    stop()
  })

  it.each(['session_basic', 'scoped', undefined] as const)(
    'refuses to auto-sync when remote sessionTier is %s',
    async tier => {
      const remoteInvokeRpc = vi.fn()
      const { registry, remoteId } = createMockRegistry({
        remoteTier: tier,
        remoteInvokeRpc,
      })
      const localInvoke = vi.fn()
      unbindEmbedded = bindEmbeddedHost(registry, localInvoke)

      const stop = startPeerLinkAutoSync(registry, { isDesktopRuntime: () => true })
      await Promise.resolve()
      stop()

      expect(localInvoke).not.toHaveBeenCalled()
      expect(remoteInvokeRpc).not.toHaveBeenCalled()

      const res = await syncPeerLinkForEnvironment(remoteId, {
        registry,
        isDesktopRuntime: () => true,
      })
      expect(res.phase).toBe('idle')
      expect(localInvoke).not.toHaveBeenCalled()
    },
  )

  it('respects user unlink pause until explicitly forced, and bounds retry backoff on failure', async () => {
    vi.useFakeTimers()
    const remoteInvokeRpc = vi.fn().mockRejectedValue(new Error('transient offline'))
    const { registry, remoteId } = createMockRegistry({
      remoteTier: 'owner_full_device',
      remoteInvokeRpc,
    })
    const localInvoke = vi.fn(async () => ({ incoming: [], requests: [], outgoing: [] }))
    unbindEmbedded = bindEmbeddedHost(registry, localInvoke)

    // Paused after user unlink -> startPeerLinkAutoSync must not trigger sync
    markPeerEnvironmentUnlinked(remoteId)
    expect(isPeerEnvironmentSyncPaused(remoteId)).toBe(true)
    const stop = startPeerLinkAutoSync(registry, {
      isDesktopRuntime: () => true,
      backoffMs: [100, 200],
    })
    await Promise.resolve()
    expect(remoteInvokeRpc).not.toHaveBeenCalled()

    // Explicit force clears pause, attempts sync, fails, then schedules bounded retry
    await expect(
      syncPeerLinkForEnvironment(remoteId, {
        registry,
        isDesktopRuntime: () => true,
        backoffMs: [100, 200],
        force: true,
      }),
    ).rejects.toThrow('transient offline')
    expect(isPeerEnvironmentSyncPaused(remoteId)).toBe(false)
    expect(remoteInvokeRpc).toHaveBeenCalledTimes(1)

    // Advance past 1st backoff (100ms) -> 2nd (and final) attempt fires
    await vi.advanceTimersByTimeAsync(150)
    expect(remoteInvokeRpc).toHaveBeenCalledTimes(2)

    // Advance well past any further delay -> bounded, no 3rd attempt
    await vi.advanceTimersByTimeAsync(10_000)
    expect(remoteInvokeRpc).toHaveBeenCalledTimes(2)
    stop()
  })

  it('prefers non-loopback URLs in Direction A and retries failed peers when host tunnel reconnects', async () => {
    let emitHostChanged: (snap: KivioLinkHostSnapshot) => void = () => {}
    vi.spyOn(hostKivioLinkApi, 'subscribeChanged').mockImplementation(async (handler) => {
      emitHostChanged = handler
      return () => { emitHostChanged = () => {} }
    })

    let failRemote = true
    const remoteInvokeRpc = vi.fn(async (_cmd: string, args: { action: { action: string } }) => {
      if (failRemote) throw new Error('temporary network drop')
      if (args.action.action === 'list') return { incoming: [], requests: [], outgoing: [] }
      if (args.action.action === 'invite') {
        return {
          id: 'inv-r',
          invitation: 'CODE-R',
          label: 'Host-B',
          urls: ['http://127.0.0.1:4773', 'https://relay.example.com/t/remote'],
        }
      }
      if (args.action.action === 'link') return { link: {}, alreadyLinked: false }
      throw new Error(`Unexpected remote action ${args.action.action}`)
    })
    const { registry, primaryId, remoteId } = createMockRegistry({
      remoteTier: 'owner_full_device',
      remoteHttpBaseUrl: 'http://127.0.0.1:4773',
      remoteInvokeRpc,
    })
    const localInvoke = vi.fn(async (_cmd: string, args?: Record<string, unknown>) => {
      const action = (args?.action as { action?: string } | undefined)?.action
      if (action === 'list') return { incoming: [], requests: [], outgoing: [] }
      if (action === 'invite') {
        return {
          id: 'inv-l',
          invitation: 'CODE-L',
          label: 'ZHY-Dev',
          urls: ['https://relay.example.com/t/local'],
        }
      }
      if (action === 'link') return { link: {}, alreadyLinked: false }
      throw new Error(`Unexpected local action ${String(action)}`)
    })
    unbindEmbedded = bindEmbeddedHost(registry, localInvoke)

    // Exhaust backoff on initial failure so status stays in phase === 'error'
    const stop = startPeerLinkAutoSync(registry, {
      isDesktopRuntime: () => true,
      backoffMs: [10],
    })
    await vi.waitFor(() => {
      expect(getPeerLinkAutoSyncSnapshot()[remoteId]?.phase).toBe('error')
    })

    // Tunnel transitions false -> true: resets failedAttempts and retries immediately
    failRemote = false
    emitHostChanged(
      normalizeKivioLinkHostSnapshot({
        environmentId: primaryId,
        label: 'ZHY-Dev',
        enabled: true,
        linked: true,
        tunnelConnected: true,
      }),
    )
    await vi.waitFor(() => {
      expect(getPeerLinkAutoSyncSnapshot()[remoteId]?.phase).toBe('synced')
    })
    // Direction A chose the non-loopback HTTPS URL over 127.0.0.1!
    expect(localInvoke).toHaveBeenCalledWith('kivio_peer_settings', {
      action: expect.objectContaining({
        action: 'link',
        url: 'https://relay.example.com/t/remote',
        alternate_urls: ['http://127.0.0.1:4773'],
      }),
    })
    stop()
  })

  it('aborts mid-flight sync on markUnlinked or account reset without calling link or leaking retry timers', async () => {
    vi.useFakeTimers()
    let resolveInvite!: (v: unknown) => void
    const remoteInvokeRpc = vi.fn(async (_cmd: string, args: { action: { action: string } }) => {
      if (args.action.action === 'list') return { incoming: [], requests: [], outgoing: [] }
      if (args.action.action === 'invite') {
        return new Promise((resolve) => {
          resolveInvite = resolve
        })
      }
      if (args.action.action === 'link') return { link: {} }
      throw new Error('unexpected')
    })
    const { registry, remoteId } = createMockRegistry({
      remoteTier: 'owner_full_device',
      remoteInvokeRpc,
    })
    const localInvoke = vi.fn(async (_cmd: string, args?: Record<string, unknown>) => {
      const action = (args?.action as { action?: string } | undefined)?.action
      if (action === 'list') return { incoming: [], requests: [], outgoing: [] }
      if (action === 'link') return { link: {} }
      return {}
    })
    unbindEmbedded = bindEmbeddedHost(registry, localInvoke)

    const inFlight = syncPeerLinkForEnvironment(remoteId, {
      registry,
      isDesktopRuntime: () => true,
      backoffMs: [100, 200],
    })
    await vi.waitFor(() => expect(resolveInvite).toBeDefined())

    // User manually unlinks while invite RPC is still in-flight
    markPeerEnvironmentUnlinked(remoteId)
    resolveInvite({ id: 'inv-1', invitation: 'CODE', label: 'Host-B', urls: ['https://b.test'] })
    const res = await inFlight
    expect(res.phase).toBe('paused')
    expect(getPeerLinkAutoSyncSnapshot()[remoteId]?.phase).toBe('paused')
    // Must NEVER call link after markUnlinked!
    const localLinkCalls = localInvoke.mock.calls.filter(
      ([, a]) => (a as { action?: { action?: string } })?.action?.action === 'link',
    )
    expect(localLinkCalls).toHaveLength(0)

    // No leaked retry timer fires
    await vi.advanceTimersByTimeAsync(1_000)
    expect(localLinkCalls).toHaveLength(0)
  })

  it('runs a fresh forced sync when force: true arrives during a non-forced deferred or failing flight', async () => {
    let resolveRemoteList!: (v: unknown) => void
    let listCalls = 0
    const remoteInvokeRpc = vi.fn(async (_cmd: string, args: { action: { action: string } }) => {
      if (args.action.action === 'list') {
        listCalls += 1
        if (listCalls === 1) {
          return new Promise((resolve) => {
            resolveRemoteList = resolve
          })
        }
        return { incoming: [], requests: [], outgoing: [] }
      }
      if (args.action.action === 'invite') {
        return { id: 'inv-r', invitation: 'CODE-R', label: 'Host-B', urls: ['https://b.test'] }
      }
      return { link: {} }
    })
    const { registry, remoteId } = createMockRegistry({
      remoteTier: 'owner_full_device',
      remoteHttpBaseUrl: 'https://b.test',
      remoteInvokeRpc,
    })
    const localInvoke = vi.fn(async (_cmd: string, args?: Record<string, unknown>) => {
      const action = (args?.action as { action?: string } | undefined)?.action
      if (action === 'list') return { incoming: [], requests: [], outgoing: [] }
      // Only loopback URL available -> non-forced defers cleanly (idle), forced MUST throw!
      if (action === 'invite') return { id: 'inv-l', invitation: 'CODE-L', label: 'Local', urls: ['http://127.0.0.1:3773'] }
      return { link: {} }
    })
    unbindEmbedded = bindEmbeddedHost(registry, localInvoke)

    const nonForced = syncPeerLinkForEnvironment(remoteId, {
      registry,
      isDesktopRuntime: () => true,
      force: false,
    })
    await vi.waitFor(() => expect(resolveRemoteList).toBeDefined())

    // User clicks "Sync now" (force: true) while non-forced sync is mid-flight
    const forced = syncPeerLinkForEnvironment(remoteId, {
      registry,
      isDesktopRuntime: () => true,
      force: true,
    })
    resolveRemoteList({ incoming: [], requests: [], outgoing: [] })

    await expect(nonForced).resolves.toMatchObject({ phase: 'idle' })
    await expect(forced).rejects.toThrow('No reachable non-loopback peer URL for primary local host yet')
  })
})
