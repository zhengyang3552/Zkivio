import { afterEach, describe, expect, it, vi } from 'vitest'
import { resetClientCacheDbForTests } from '../utils/clientCacheDb'
import type { ConnectionCatalogEntry } from './model'
import type { EnvironmentRpcSession } from './session'
import { setListScrolling } from './scrollIdle'
import {
  createBrowserEnvironmentCacheStorage,
  createBrowserShellCacheStorage,
  EnvironmentShellController,
  SHELL_SYNC_WATCHDOG_TIMEOUT_MS,
  type ShellCacheStorage,
} from './shellState'
import { normalizeShellSnapshot } from './shellReducer'
import { EnvironmentSupervisor } from './supervisor'

const environmentId = 'host'
const entry: ConnectionCatalogEntry = {
  target: { kind: 'Direct', environmentId, connectionId: 'c1', label: 'Host' },
  profile: null,
  enabled: false,
}

type Frame = Record<string, unknown>
const snapshot = (sequence: number, title = 'Thread') => ({
  type: 'shell_snapshot', mode: 'snapshot', sequence,
  snapshot: { snapshotSequence: sequence, threads: [{ id: 'thread', title }] },
})
const update = (sequence: number, title: string) => ({
  type: 'shell_event', sequence,
  event: {
    sequence, aggregateKind: 'conversation', aggregateId: 'thread',
    eventType: 'conversation.upserted', payload: { title },
  },
})

function route() {
  const listeners = new Set<(frame: Frame) => void>()
  const sent: Frame[] = []
  const fetch = vi.fn<EnvironmentRpcSession['fetchAuthorized']>()
  const session: EnvironmentRpcSession = {
    prepared: {
      target: entry.target, environmentId, label: 'Host',
      httpBaseUrl: 'https://host.test', socketUrl: 'wss://host.test',
      httpAuthorization: { kind: 'SameOriginCookie' },
      descriptor: {
        environmentId, label: 'Host', serverVersion: '4', protocolVersion: 1, capabilities: {}, platform: { os: 'linux', arch: 'x86_64' },
      },
    },
    ready: Promise.resolve({ environmentId, protocolVersion: 1 }),
    closed: new Promise(() => {}),
    subscribeFrames(cb) {
      listeners.add(cb)
      return () => listeners.delete(cb)
    },
    sendFrame: frame => sent.push(frame),
    fetchAuthorized: fetch,
    close: vi.fn(),
    getInboundFrames: () => 1,
    isAwaitingReply: () => false,
    updateHttpAuthorization: vi.fn(),
    probe: vi.fn(),
    invokeRpc: vi.fn(),
    onEndpointsReported: () => () => {},
  }
  return { session, sent, fetch, listeners, emit: (frame: Frame) => listeners.forEach(cb => cb(frame)) }
}

const disposals: (() => void)[] = []
afterEach(() => {
  for (const dispose of disposals.splice(0)) dispose()
  resetClientCacheDbForTests()
  vi.useRealTimers()
})

async function setup(cache?: ShellCacheStorage) {
  vi.useFakeTimers()
  let current = route()
  const supervisor = new EnvironmentSupervisor({
    entry,
    driver: {
      connect: async () => ({
        prepared: current.session.prepared, session: current.session,
        cleanup: () => {}, refusedRouteIds: [],
      }),
      preflight: async () => 'ready',
      checkHost: async () => 'answered',
    },
  })
  const save = vi.fn(async () => {})
  const controller = new EnvironmentShellController({
    environmentId, supervisor, cache: cache ?? { load: async () => null, save },
  })
  disposals.push(() => { controller.dispose(); supervisor.dispose() })
  await controller.init()
  const connect = async () => {
    supervisor.connect()
    await vi.advanceTimersByTimeAsync(0)
    expect(supervisor.getSession()).toBe(current.session)
    return current
  }
  const reconnect = () => {
    supervisor.disconnect()
    current = route()
    return connect()
  }
  return { controller, first: await connect(), reconnect, save }
}

describe('Shell stream recovery on the host protocol', () => {
  it('repairs a stalled directory promptly and retries one transient read without redialing', async () => {
    const { controller, first } = await setup()
    first.fetch.mockResolvedValueOnce(new Response(null, { status: 503 }))
      .mockResolvedValueOnce(Response.json(snapshot(22)))
    await vi.advanceTimersByTimeAsync(4_999)
    expect(first.fetch).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1)
    expect(first.fetch).toHaveBeenCalledOnce()
    await vi.advanceTimersByTimeAsync(1_000)
    expect(first.fetch).toHaveBeenCalledTimes(2)
    expect(first.session.close).not.toHaveBeenCalled()
    expect(controller.getState()).toMatchObject({ status: 'live', snapshot: { snapshotSequence: 22 } })
  })

  it('keeps the last confirmed catalog on timeout and bounds the number of fallback reads', async () => {
    const { controller, first, reconnect } = await setup()
    first.emit(snapshot(5))
    const next = await reconnect()
    next.fetch.mockImplementation((_, init) => new Promise((_, reject) => {
      init?.signal?.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')))
    }))
    await vi.advanceTimersByTimeAsync(60_000)
    expect(next.fetch).toHaveBeenCalledTimes(2)
    expect(controller.getState()).toMatchObject({ status: 'cached', snapshot: { snapshotSequence: 5 } })
    expect(controller.getState().error).toBeTruthy()
    next.emit(update(6, 'Partial'))
    expect(controller.getState().status).not.toBe('live')
    expect(controller.getState().error).toBeTruthy()
    next.emit(snapshot(7))
    expect(controller.getState()).toMatchObject({ status: 'live', error: null })
  })

  it('refuses an incomplete HTTP bootstrap instead of waiting for another HTTP frame', async () => {
    const { first, controller } = await setup()
    first.fetch.mockResolvedValueOnce(Response.json({ ...snapshot(8), synchronized: false }))
    await vi.advanceTimersByTimeAsync(60_000)
    expect(first.fetch).toHaveBeenCalledOnce()
    expect(controller.getState()).toMatchObject({ status: 'empty', snapshot: null, error: 'Invalid shell response' })
  })

  it.each(['socket', 'disconnected'] as const)('cancels queued recovery after %s', async action => {
    const { first, reconnect } = await setup()
    first.fetch.mockRejectedValueOnce(new TypeError('Network unavailable'))
    await vi.advanceTimersByTimeAsync(5_000)
    if (action === 'socket') first.emit(snapshot(4))
    else (await reconnect()).emit(snapshot(8))
    await vi.advanceTimersByTimeAsync(30_000)
    expect(first.fetch).toHaveBeenCalledOnce()
  })

  it('does not retry permission errors automatically and allows a later explicit refresh', async () => {
    const { first, controller } = await setup()
    first.fetch.mockResolvedValueOnce(new Response(null, { status: 403 }))
      .mockResolvedValueOnce(Response.json(snapshot(9)))
    await vi.advanceTimersByTimeAsync(60_000)
    expect(first.fetch).toHaveBeenCalledOnce()
    expect(controller.getState().error).toContain('403')
    controller.retrySynchronization()
    controller.retrySynchronization()
    await vi.advanceTimersByTimeAsync(0)
    expect(first.fetch).toHaveBeenCalledTimes(2)
    expect(controller.getState().status).toBe('live')
  })

  it('consumes resolved rows in HTTP changes, not the paired dirty metadata', async () => {
    const { controller, first } = await setup()
    first.emit(snapshot(10))
    const meta = { aggregateKind: 'conversation', aggregateId: 'thread', sequence: 44 }
    first.fetch.mockResolvedValueOnce(Response.json({
      mode: 'changes', sequence: 44, throughSequence: 44, changes: [meta],
      rows: [{ ...meta, deleted: false, row: { title: 'Renamed' } }],
    }))
    await controller.syncViaHttp()
    const { snapshot: latest, removedAt } = controller.getState()
    expect(latest?.threads[0]?.title).toBe('Renamed')
    expect(latest?.snapshotSequence).toBe(44)
    expect(removedAt.has('thread')).toBe(false)
  })

  it('backfills multiple ancestors without consuming the wakeup or following event', async () => {
    const { controller, first } = await setup()
    first.emit(snapshot(10))
    first.emit({
      type: 'shell_ancestor_backfill', sequence: 11, wokenConversationId: 'thread',
      ancestors: [{ id: 'root', title: 'Root' }, { id: 'parent', title: 'Parent' }],
    })
    expect(controller.getState().snapshot?.snapshotSequence).toBe(10)
    expect(first.sent.at(-1)).toMatchObject({ type: 'shell_ack', sequence: 10 })
    first.emit(update(11, 'Awake'))
    expect(controller.getState().snapshot?.threads.map(row => row.title)).toEqual(['Awake', 'Root', 'Parent'])
    first.emit(update(12, 'Finished'))
    expect(controller.getState().snapshot?.threads[0].title).toBe('Finished')
  })

  it('replaces a missing live sequence with one full resubscription and a fresh watchdog', async () => {
    const { controller, first } = await setup()
    first.emit(snapshot(10))
    first.emit(update(10, 'Duplicate'))
    first.emit(update(12, 'Skipped 11'))
    first.emit(update(13, 'Still missing 11'))
    expect(controller.getState()).toMatchObject({ status: 'synchronizing', snapshot: { snapshotSequence: 10 } })
    expect(first.sent.filter(f => f.type === 'subscribe_shell')).toEqual([
      { type: 'subscribe_shell' }, { type: 'subscribe_shell' },
    ])
    first.fetch.mockResolvedValueOnce(Response.json(snapshot(15, 'Recovered')))
    await vi.advanceTimersByTimeAsync(SHELL_SYNC_WATCHDOG_TIMEOUT_MS)
    expect(first.fetch.mock.calls[0][0]).toBe('/api/v1/shell')
    expect(controller.getState()).toMatchObject({ status: 'live', snapshot: { snapshotSequence: 15 } })
  })

  it('does not acknowledge an incomplete replay on reconnect', async () => {
    const { controller, first, reconnect } = await setup()
    first.emit(snapshot(10))
    const next = await reconnect()
    expect(next.sent[0]).toMatchObject({ resumeFrom: 10 })
    next.emit({ type: 'shell_events', events: [update(11, 'New').event], throughSequence: 13 })
    expect(controller.getState()).toMatchObject({ status: 'synchronizing', snapshot: { snapshotSequence: 10 } })
    expect(next.sent.at(-1)).toEqual({ type: 'subscribe_shell' })
    next.emit(snapshot(13))
    expect(controller.getState()).toMatchObject({ status: 'live', snapshot: { snapshotSequence: 13 } })
  })

  it.each(['replace', 'dispose', 'socket'] as const)('isolates a late HTTP response after %s', async action => {
    const { controller, first, reconnect, save } = await setup()
    first.emit(snapshot(10))
    let respond!: (res: Response) => void
    first.fetch.mockReturnValueOnce(new Promise(resolve => { respond = resolve }))
    const pending = controller.syncViaHttp()
    if (action === 'dispose') controller.dispose()
    if (action === 'replace') (await reconnect()).emit(snapshot(12))
    if (action === 'socket') first.emit(update(11, 'Newer'))
    const before = controller.getState()
    await vi.advanceTimersByTimeAsync(0)
    save.mockClear()
    respond(Response.json(snapshot(9, 'Stale')))
    await pending
    expect(controller.getState()).toBe(before)
    if (action !== 'socket') expect(first.listeners.size).toBe(0)
    expect(save).not.toHaveBeenCalled()
  })

  it('accepts a genuine rewind on a new connection but not a late bootstrap on the live one', async () => {
    const { controller, first, reconnect } = await setup()
    first.fetch.mockResolvedValueOnce(Response.json(snapshot(12)))
    await controller.syncViaHttp()
    first.emit(snapshot(9))
    expect(controller.getState().snapshot?.snapshotSequence).toBe(12)
    const next = await reconnect()
    next.emit(snapshot(4))
    expect(controller.getState().snapshot?.snapshotSequence).toBe(4)
    expect(controller.getState().commandHistory?.rewind?.bootstrap).toBe(true)
  })

  it('clears a deletion when a later row restores the same thread', async () => {
    const { controller, first } = await setup()
    first.emit(snapshot(10))
    first.emit({
      type: 'shell_changes', sequence: 13,
      rows: [{ aggregateKind: 'conversation', aggregateId: 'thread', deleted: true }],
    })
    expect(controller.getState().removedAt.has('thread')).toBe(true)
    first.emit(update(14, 'Restored'))
    expect(controller.getState().removedAt.has('thread')).toBe(false)
  })

  it('does not persist a queued cache write after disposal', async () => {
    const setItem = vi.fn()
    vi.stubGlobal('localStorage', { getItem: () => null, setItem, removeItem: vi.fn() })
    try {
      const cache = createBrowserShellCacheStorage()
      const { controller, first } = await setup(cache)
      setListScrolling(true)
      first.emit(snapshot(10))
      controller.dispose()
      setListScrolling(false)
      await vi.advanceTimersByTimeAsync(0)
      expect(setItem).not.toHaveBeenCalled()
      expect(await cache.load(environmentId)).toBeNull()
    } finally {
      setListScrolling(false)
      vi.unstubAllGlobals()
    }
  })

  it('migrates legacy localStorage shell cache once and removes the legacy key', async () => {
    const legacy = new Map<string, string>()
    const legacyOrigin = {
      serverVersion: '4.0.9',
      databaseMigration: 12,
      omitIdleSubagents: true,
      omitOlderSettled: true,
      snapshotAt: 1_700_000_000_000,
    }
    legacy.set(
      'kivio:shell-cache:legacy-env',
      JSON.stringify({
        schemaVersion: 1,
        environmentId: 'legacy-env',
        snapshot: normalizeShellSnapshot({ snapshotSequence: 77, threads: [{ id: 't-legacy', title: 'Legacy' }] }),
        origin: legacyOrigin,
      }),
    )
    const setItem = vi.fn((key: string, value: string) => {
      legacy.set(key, value)
    })
    const removeItem = vi.fn((key: string) => {
      legacy.delete(key)
    })
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => legacy.get(key) ?? null,
      setItem,
      removeItem,
    })

    try {
      const cache = createBrowserShellCacheStorage()
      const migrated = await cache.load('legacy-env')
      expect(migrated?.snapshot.snapshotSequence).toBe(77)
      expect(migrated?.origin).toEqual(legacyOrigin)
      expect(removeItem).toHaveBeenCalledWith('kivio:shell-cache:legacy-env')
      expect(legacy.has('kivio:shell-cache:legacy-env')).toBe(false)
      expect(setItem).not.toHaveBeenCalled()

      // Second read comes purely from the migrated client cache without touching localStorage again.
      const second = await cache.load('legacy-env')
      expect(second?.snapshot.snapshotSequence).toBe(77)
      expect(setItem).not.toHaveBeenCalled()

      // Saving a new snapshot never writes back to localStorage.
      await cache.save('legacy-env', normalizeShellSnapshot({ snapshotSequence: 80 }), legacyOrigin)
      expect(setItem).not.toHaveBeenCalled()
      expect((await cache.load('legacy-env'))?.snapshot.snapshotSequence).toBe(80)
    } finally {
      vi.unstubAllGlobals()
    }
  })

  it('persists server-config, thread snapshots, and vcs-refs via browser environment cache storage', async () => {
    const envCache = createBrowserEnvironmentCacheStorage()
    await envCache.saveServerConfig('env-x', { serverVersion: '4.1.0' })
    await envCache.saveThread('env-x', 'thread-1', { id: 'thread-1', title: 'Compact' })
    await envCache.saveVcsRefs('env-x', '/repo/a', { branches: ['main'] })
    await envCache.saveVcsRefs('env-x', '/repo/b', { branches: ['dev'] })
    await envCache.saveVcsRefs('env-y', '/repo/a', { branches: ['other'] })

    expect(await envCache.loadServerConfig('env-x')).toEqual({ serverVersion: '4.1.0' })
    expect(await envCache.loadThread('env-x', 'thread-1')).toEqual({ id: 'thread-1', title: 'Compact' })
    expect(await envCache.loadVcsRefs('env-x', '/repo/a')).toEqual({ branches: ['main'] })

    await envCache.clearVcsRefs('env-x')
    expect(await envCache.loadVcsRefs('env-x', '/repo/a')).toBeNull()
    expect(await envCache.loadVcsRefs('env-x', '/repo/b')).toBeNull()
    expect(await envCache.loadVcsRefs('env-y', '/repo/a')).toEqual({ branches: ['other'] })
    expect(await envCache.loadServerConfig('env-x')).toEqual({ serverVersion: '4.1.0' })

    await envCache.clearEnvironment('env-x')
    expect(await envCache.loadServerConfig('env-x')).toBeNull()
    expect(await envCache.loadThread('env-x', 'thread-1')).toBeNull()
  })

  it('forgets the saved list before re-pairing and cancels writes still waiting for idle', async () => {
    const values = new Map<string, string>()
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => values.get(key) ?? null,
      setItem: (key: string, value: string) => values.set(key, value),
      removeItem: (key: string) => values.delete(key),
    })
    try {
      const cache = createBrowserShellCacheStorage()
      const { controller, first } = await setup(cache)
      first.emit(snapshot(10))
      await vi.advanceTimersByTimeAsync(0)
      expect((await cache.load(environmentId))?.snapshot.snapshotSequence).toBe(10)
      setListScrolling(true)
      first.emit(update(11, 'Old account'))
      controller.dispose({ forgetCache: true })
      expect(await cache.load(environmentId)).toBeNull()
      setListScrolling(false)
      await vi.advanceTimersByTimeAsync(0)
      expect(await cache.load(environmentId)).toBeNull()
    } finally {
      setListScrolling(false)
      vi.unstubAllGlobals()
    }
  })

  it('does not let a delayed watchdog error demote a live socket', async () => {
    const { controller, first } = await setup()
    let reject!: (reason: Error) => void
    first.fetch.mockReturnValueOnce(new Promise((_, fail) => { reject = fail }))
    await vi.advanceTimersByTimeAsync(SHELL_SYNC_WATCHDOG_TIMEOUT_MS)
    first.emit(snapshot(10))
    reject(new Error('late failure'))
    await vi.advanceTimersByTimeAsync(0)
    expect(controller.getState()).toMatchObject({ status: 'live', error: null })
  })
})
