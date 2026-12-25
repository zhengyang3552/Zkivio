// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import * as contracts from '../api/environmentContracts'
import { resetClientCacheDbForTests } from '../utils/clientCacheDb'
import type { ConnectionDriver } from './driver'
import type { ConnectionCatalogEntry, PreparedConnection } from './model'
import { EnvironmentRegistry } from './registry'
import {
  buildCachedServerConfig,
  openEnvironmentRpcSession,
  type CachedServerConfig,
  type EnvironmentRpcSession,
  type ServerConfigCacheAdapter,
  type WebSocketLike,
} from './session'
import { createBrowserEnvironmentCacheStorage } from './shellState'

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((done) => {
    resolve = done
  })
  return { promise, resolve }
}

function makeDescriptor(
  overrides: Partial<contracts.ExecutionEnvironmentDescriptor> = {},
): contracts.ExecutionEnvironmentDescriptor {
  return {
    environmentId: 'env-remote',
    label: 'Workstation',
    serverVersion: '4.1.0',
    protocolVersion: 2,
    dbMigration: '20261219',
    platform: { os: 'darwin', arch: 'arm64', machine: 'mac-studio' },
    alwaysOn: true,
    capabilities: {
      repositoryIdentity: true,
      commandStatusLookup: true,
      wsAckWindow: 12,
    },
    ...overrides,
  }
}

function makeFakeSocket() {
  const sent: string[] = []
  let readyState = 0
  const socket: WebSocketLike & {
    emitOpen: () => void
    emitMessage: (payload: Record<string, unknown>) => void
    emitClose: (code?: number, reason?: string) => void
  } = {
    get readyState() {
      return readyState
    },
    onopen: null,
    onmessage: null,
    onclose: null,
    onerror: null,
    send(data: string) {
      sent.push(data)
    },
    close() {
      readyState = 3
    },
    emitOpen() {
      readyState = 1
      socket.onopen?.({})
    },
    emitMessage(payload: Record<string, unknown>) {
      socket.onmessage?.({ data: JSON.stringify(payload) })
    },
    emitClose(code = 1000, reason = '') {
      readyState = 3
      socket.onclose?.({ code, reason })
    },
  }
  return { socket, sent }
}

describe('server-config IndexedDB wiring', () => {
  const store = new Map<string, string>()

  beforeEach(() => {
    store.clear()
    resetClientCacheDbForTests()
    vi.spyOn(contracts, 'clientPrivateStoreRead').mockImplementation(
      async (key) => store.get(key) ?? null,
    )
    vi.spyOn(contracts, 'clientPrivateStoreWrite').mockImplementation(async (key, value) => {
      if (value === null) store.delete(key)
      else store.set(key, value)
    })
  })

  afterEach(() => {
    resetClientCacheDbForTests()
    vi.restoreAllMocks()
  })

  it('hydrates cached server-config on registry startup before handshake completes, then replaces and persists on live handshake', async () => {
    const envCache = createBrowserEnvironmentCacheStorage()
    const cachedDescriptor = makeDescriptor({
      serverVersion: '4.0.8',
      capabilities: { repositoryIdentity: true, commandStatusLookup: false, wsAckWindow: 8 },
    })
    await envCache.saveServerConfig('env-remote', buildCachedServerConfig(cachedDescriptor))

    const entry: ConnectionCatalogEntry = {
      target: {
        kind: 'Direct',
        connectionId: 'direct:env-remote:https://host.example',
        environmentId: 'env-remote',
        label: 'Workstation',
      },
      profile: {
        kind: 'DirectProfile',
        connectionId: 'direct:env-remote:https://host.example',
        environmentId: 'env-remote',
        label: 'Workstation',
        httpBaseUrl: 'https://host.example',
        wsBaseUrl: 'wss://host.example',
      },
      enabled: true,
    }
    store.set('catalog', JSON.stringify({ entries: [entry], removedRelayEnvironmentIds: [] }))

    const connectDeferred = deferred<Awaited<ReturnType<ConnectionDriver['connect']>>>()
    const driver: ConnectionDriver = {
      connect: () => connectDeferred.promise,
      checkHost: async () => 'silent',
      preflight: async () => 'silent',
    }

    const registry = new EnvironmentRegistry({ driver, envCache })
    try {
      await registry.start()

      // Immediately available before live handshake completes!
      const beforeHandshake = registry.getServerConfig('env-remote')
      expect(beforeHandshake).toMatchObject({
        environmentId: 'env-remote',
        serverVersion: '4.0.8',
        capabilities: { repositoryIdentity: true, commandStatusLookup: false, wsAckWindow: 8 },
      })
      expect(registry.getSnapshot().serverConfigs['env-remote']).toEqual(beforeHandshake)

      // Complete live handshake with upgraded host version & capabilities
      const liveDescriptor = makeDescriptor({
        serverVersion: '4.1.2',
        capabilities: { repositoryIdentity: true, commandStatusLookup: true, wsAckWindow: 16 },
      })
      const liveSession: EnvironmentRpcSession = {
        prepared: {
          environmentId: 'env-remote',
          label: 'Workstation',
          httpBaseUrl: 'https://host.example',
          socketUrl: 'wss://host.example/ws/v1',
          httpAuthorization: { kind: 'Bearer', token: 'secret-token-must-not-cache' },
          target: entry.target,
          descriptor: liveDescriptor,
        },
        ready: Promise.resolve({
          protocolVersion: 3,
          environmentId: 'env-remote',
          sessionId: 'sess-secret-id',
          ackWindow: 16,
          workspaceWatch: true,
        }),
        closed: new Promise(() => {}),
        getInboundFrames: () => 1,
        isAwaitingReply: () => false,
        updateHttpAuthorization: () => {},
        probe: async () => {},
        sendFrame: () => {},
        subscribeFrames: () => () => {},
        onEndpointsReported: () => () => {},
        invokeRpc: async () => null as never,
        fetchAuthorized: async () => new Response(null),
        close: () => {},
      }

      connectDeferred.resolve({
        prepared: liveSession.prepared,
        session: liveSession,
        cleanup: () => {},
        refusedRouteIds: [],
      })

      await vi.waitFor(() => {
        expect(registry.getServerConfig('env-remote')?.serverVersion).toBe('4.1.2')
      })

      const liveConfig = registry.getServerConfig('env-remote')
      expect(liveConfig).toMatchObject({
        environmentId: 'env-remote',
        serverVersion: '4.1.2',
        protocolVersion: 3,
        ackWindow: 16,
        workspaceWatch: true,
        capabilities: { repositoryIdentity: true, commandStatusLookup: true, wsAckWindow: 16 },
      })
      // Never persists credentials, tokens, or session IDs
      expect(JSON.stringify(liveConfig)).not.toMatch(/secret-token|sess-secret-id/)

      // Persisted cleanly in IndexedDB for next reload
      const persisted = await envCache.loadServerConfig<CachedServerConfig>('env-remote')
      expect(persisted?.serverVersion).toBe('4.1.2')
      expect(persisted?.workspaceWatch).toBe(true)

      // Removing environment clears server-config cache cleanly
      await registry.removeEnvironment('env-remote')
      expect(registry.getServerConfig('env-remote')).toBeNull()
      expect(await envCache.loadServerConfig('env-remote')).toBeNull()
    } finally {
      registry.dispose()
    }
  })

  it('never overwrites live server-config with a delayed cached read', async () => {
    const delayedLoad = deferred<CachedServerConfig | null>()
    const baseCache = createBrowserEnvironmentCacheStorage()
    const envCache = {
      ...baseCache,
      loadServerConfig: vi.fn(() => delayedLoad.promise as Promise<never>),
      saveServerConfig: vi.fn(baseCache.saveServerConfig),
    }

    const entry: ConnectionCatalogEntry = {
      target: {
        kind: 'Direct',
        connectionId: 'direct:env-race:https://race.example',
        environmentId: 'env-race',
        label: 'Race Host',
      },
      profile: {
        kind: 'DirectProfile',
        connectionId: 'direct:env-race:https://race.example',
        environmentId: 'env-race',
        label: 'Race Host',
        httpBaseUrl: 'https://race.example',
        wsBaseUrl: 'wss://race.example',
      },
      enabled: true,
    }

    const liveDescriptor = makeDescriptor({
      environmentId: 'env-race',
      label: 'Race Host',
      serverVersion: '5.0.0',
    })
    const liveSession: EnvironmentRpcSession = {
      prepared: {
        environmentId: 'env-race',
        label: 'Race Host',
        httpBaseUrl: 'https://race.example',
        socketUrl: 'wss://race.example/ws/v1',
        httpAuthorization: { kind: 'LocalDaemon' },
        target: entry.target,
        descriptor: liveDescriptor,
      },
      ready: Promise.resolve({ protocolVersion: 2, environmentId: 'env-race', ackWindow: 14 }),
      closed: new Promise(() => {}),
      getInboundFrames: () => 1,
      isAwaitingReply: () => false,
      updateHttpAuthorization: () => {},
      probe: async () => {},
      sendFrame: () => {},
      subscribeFrames: () => () => {},
      onEndpointsReported: () => () => {},
      invokeRpc: async () => null as never,
      fetchAuthorized: async () => new Response(null),
      close: () => {},
    }

    const driver: ConnectionDriver = {
      connect: async () => ({
        prepared: liveSession.prepared,
        session: liveSession,
        cleanup: () => {},
        refusedRouteIds: [],
      }),
      checkHost: async () => 'silent',
      preflight: async () => 'silent',
    }

    const registry = new EnvironmentRegistry({ driver, envCache })
    try {
      store.set('catalog', JSON.stringify({ entries: [entry], removedRelayEnvironmentIds: [] }))
      const startPromise = registry.start()

      // Live handshake finishes while loadServerConfig is still pending
      await vi.waitFor(() => {
        expect(registry.getServerConfig('env-race')?.serverVersion).toBe('5.0.0')
      })

      // Older cached config resolves late — must be discarded
      delayedLoad.resolve(
        buildCachedServerConfig(
          makeDescriptor({ environmentId: 'env-race', serverVersion: '3.9.0' }),
        ),
      )
      await startPromise
      expect(registry.getServerConfig('env-race')?.serverVersion).toBe('5.0.0')
    } finally {
      registry.dispose()
    }
  })

  it('wires serverConfigCache into openEnvironmentRpcSession before and after WS hello without persisting mismatched hosts', async () => {
    const cached = buildCachedServerConfig(
      makeDescriptor({
        environmentId: 'env-ws',
        serverVersion: '4.0.9',
        capabilities: { wsAckWindow: 4, threadHandoff: true },
      }),
    )
    const savedConfigs: Array<{ id: string; config: unknown }> = []
    const cacheAdapter: ServerConfigCacheAdapter = {
      loadServerConfig: vi.fn(async () => cached as never),
      saveServerConfig: vi.fn(async (id, config) => {
        savedConfigs.push({ id, config })
        return true
      }),
    }

    const prepared: PreparedConnection = {
      environmentId: 'env-ws',
      label: 'WS Host',
      httpBaseUrl: 'https://ws.example',
      socketUrl: 'wss://ws.example/ws/v1',
      httpAuthorization: { kind: 'LocalDaemon' },
      target: {
        kind: 'Direct',
        connectionId: 'direct:env-ws:https://ws.example',
        environmentId: 'env-ws',
        label: 'WS Host',
      },
    }

    const { socket } = makeFakeSocket()
    const session = openEnvironmentRpcSession({
      prepared,
      auth: { buildAuthorizedHttpHeaders: async () => ({}) } as never,
      createWebSocket: () => socket,
      serverConfigCache: cacheAdapter,
    })

    // Cached metadata is hydrated before hello completes
    await vi.waitFor(() => {
      expect(session.getServerConfig?.()?.serverVersion).toBe('4.0.9')
      expect(session.getServerConfig?.()?.capabilities.threadHandoff).toBe(true)
    })

    socket.emitOpen()
    socket.emitMessage({
      type: 'hello',
      protocolVersion: 3,
      environmentId: 'env-ws',
      ackWindow: 16,
      workspaceWatch: true,
    })
    await session.ready

    expect(session.getServerConfig?.()).toMatchObject({
      environmentId: 'env-ws',
      protocolVersion: 3,
      ackWindow: 16,
      workspaceWatch: true,
    })
    expect(savedConfigs).toHaveLength(1)
    expect(savedConfigs[0]?.id).toBe('env-ws')
    session.close()

    // Mismatched environmentId in hello must fail and NEVER save config
    const { socket: badSocket } = makeFakeSocket()
    const badSession = openEnvironmentRpcSession({
      prepared,
      auth: { buildAuthorizedHttpHeaders: async () => ({}) } as never,
      createWebSocket: () => badSocket,
      serverConfigCache: cacheAdapter,
    })
    badSocket.emitOpen()
    badSocket.emitMessage({
      type: 'hello',
      protocolVersion: 3,
      environmentId: 'env-wrong',
    })
    await expect(badSession.ready).rejects.toThrow(/Expected environment env-ws/)
    expect(savedConfigs).toHaveLength(1)
  })
})
