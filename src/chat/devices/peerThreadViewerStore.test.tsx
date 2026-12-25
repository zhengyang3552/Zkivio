// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { peerLinksApi, peerThreadRelayApi, type PeerThreadStreamEventPayload } from '../../api/peerHandoffContracts'
import { AppNoticeHost } from '../../components/AppNotice'
import * as appNoticeStore from '../../components/appNoticeStore'
import {
  createBrowserEnvironmentCacheStorage,
  type EnvironmentAuxiliaryCacheStorage,
} from '../../environment-runtime/public/index'
import { resetClientCacheDbForTests } from '../../utils/clientCacheDb'
import { PeerThreadViewerDrawer } from './PeerThreadViewerDrawer'
import {
  closePeerThreadViewer,
  getPeerThreadCachedSnapshot,
  openPeerThreadViewer,
  removePeerThreadSnapshot,
  resetPeerThreadViewerStoreForTests,
  savePeerThreadSnapshot,
  setPeerThreadCacheStorageForTests,
  type CachedPeerThreadSnapshot,
} from './peerThreadViewerStore'

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

beforeEach(() => {
  setPeerThreadCacheStorageForTests(null)
  resetPeerThreadViewerStoreForTests()
  resetClientCacheDbForTests()
})

afterEach(() => {
  cleanup()
  closePeerThreadViewer()
  setPeerThreadCacheStorageForTests(null)
  resetPeerThreadViewerStoreForTests()
  resetClientCacheDbForTests()
  vi.restoreAllMocks()
})

describe('peerThreadViewerStore IndexedDB thread snapshot wiring', () => {
  it('renders cached compact thread snapshot immediately on reopen while live sync refreshes in background', async () => {
    await savePeerThreadSnapshot({
      environmentId: 'env-remote-1',
      threadId: 'thread-cached',
      title: 'Cached Remote Build',
      messages: [
        { id: 'm-old', role: 'assistant', content: 'Cached summary from previous session' },
      ],
      hasMoreHistory: false,
      nextCursor: null,
    })

    // Simulate reload: clear memory cache while keeping persisted client cache storage
    resetPeerThreadViewerStoreForTests({ keepStorage: true })

    const historyDeferred = deferred<{
      threadId: string
      messages: Array<{ id: string; role: string; content: string }>
      hasMore: boolean
      nextCursor: string | null
    }>()
    const subscribeDeferred = deferred<Awaited<ReturnType<typeof peerThreadRelayApi.subscribe>>>()

    vi.spyOn(peerThreadRelayApi, 'history').mockReturnValue(historyDeferred.promise)
    vi.spyOn(peerThreadRelayApi, 'onStreamEvent').mockResolvedValue(() => {})
    vi.spyOn(peerThreadRelayApi, 'subscribe').mockReturnValue(subscribeDeferred.promise)
    vi.spyOn(peerThreadRelayApi, 'unsubscribe').mockResolvedValue({ stopped: true })

    openPeerThreadViewer({
      environmentId: 'env-remote-1',
      threadId: 'thread-cached',
    })
    render(<PeerThreadViewerDrawer lang="en" />)

    // Cached snapshot hydrates and renders BEFORE live history/subscribe resolve
    expect(await screen.findByText('Cached summary from previous session')).toBeInTheDocument()
    expect(screen.getByText('Cached Remote Build')).toBeInTheDocument()

    // Live sync arrives and replaces placeholder cleanly + persists fresh snapshot
    await act(async () => {
      historyDeferred.resolve({
        threadId: 'thread-cached',
        messages: [
          { id: 'm-live', role: 'assistant', content: 'Fresh live output from remote host' },
        ],
        hasMore: false,
        nextCursor: null,
      })
      subscribeDeferred.resolve({
        subscriptionId: 'sub-live',
        label: 'Remote Rig',
        snapshot: {
          threadId: 'thread-cached',
          title: 'Live Remote Build',
          messages: [
            { id: 'm-live', role: 'assistant', content: 'Fresh live output from remote host' },
          ],
        },
      })
    })

    expect(await screen.findByText('Fresh live output from remote host')).toBeInTheDocument()
    expect(screen.queryByText('Cached summary from previous session')).not.toBeInTheDocument()

    // Persisted snapshot reflects the live update
    const storage = createBrowserEnvironmentCacheStorage()
    const stored = await storage.loadThread<CachedPeerThreadSnapshot>(
      'env-remote-1',
      'thread-cached',
    )
    expect(stored?.messages.map((m) => m.content)).toEqual([
      'Fresh live output from remote host',
    ])
  })

  it('never overwrites newer live snapshot with a delayed IndexedDB loadThread read', async () => {
    const delayedLoad = deferred<CachedPeerThreadSnapshot | null>()
    const base = createBrowserEnvironmentCacheStorage()
    const customStorage: EnvironmentAuxiliaryCacheStorage = {
      ...base,
      loadThread: vi.fn(() => delayedLoad.promise as Promise<never>),
      saveThread: vi.fn(base.saveThread),
      removeThread: vi.fn(base.removeThread),
    }
    setPeerThreadCacheStorageForTests(customStorage)

    openPeerThreadViewer({
      environmentId: 'env-race',
      threadId: 'thread-race',
    })

    // Live update arrives before delayed IDB hydration completes
    await savePeerThreadSnapshot({
      environmentId: 'env-race',
      threadId: 'thread-race',
      title: 'Live Title',
      messages: [{ id: 'm-2', role: 'assistant', content: 'Newer live message' }],
    })

    // Stale cached snapshot resolves late
    delayedLoad.resolve({
      environmentId: 'env-race',
      threadId: 'thread-race',
      title: 'Stale Title',
      messages: [{ id: 'm-1', role: 'assistant', content: 'Older cached message' }],
      hasMoreHistory: false,
      nextCursor: null,
      cachedAt: Date.now() - 60_000,
    })
    await Promise.resolve()

    const current = getPeerThreadCachedSnapshot()
    expect(current?.title).toBe('Live Title')
    expect(current?.messages[0]?.content).toBe('Newer live message')
  })

  it('discards stale or deleted remote threads cleanly from UI and IndexedDB', async () => {
    await savePeerThreadSnapshot({
      environmentId: 'env-del',
      threadId: 'thread-gone',
      title: 'Deleted Thread',
      messages: [{ id: 'm-stale', role: 'assistant', content: 'Stale deleted message' }],
    })
    resetPeerThreadViewerStoreForTests({ keepStorage: true })

    vi.spyOn(peerThreadRelayApi, 'history').mockRejectedValue(
      new Error('404 Thread not found'),
    )
    vi.spyOn(peerThreadRelayApi, 'onStreamEvent').mockResolvedValue(() => {})
    vi.spyOn(peerThreadRelayApi, 'subscribe').mockRejectedValue(
      new Error('Thread deleted on remote host'),
    )

    openPeerThreadViewer({
      environmentId: 'env-del',
      threadId: 'thread-gone',
    })
    render(<PeerThreadViewerDrawer lang="en" />)

    await waitFor(() => {
      expect(screen.queryByText('Stale deleted message')).not.toBeInTheDocument()
      expect(getPeerThreadCachedSnapshot()).toBeNull()
    })

    const storage = createBrowserEnvironmentCacheStorage()
    expect(await storage.loadThread('env-del', 'thread-gone')).toBeNull()
  })

  it('prevents a delayed loadThread read from resurrecting an explicitly removed thread', async () => {
    const delayedLoad = deferred<CachedPeerThreadSnapshot | null>()
    const base = createBrowserEnvironmentCacheStorage()
    const customStorage: EnvironmentAuxiliaryCacheStorage = {
      ...base,
      loadThread: vi.fn(() => delayedLoad.promise as Promise<never>),
      removeThread: vi.fn(base.removeThread),
    }
    setPeerThreadCacheStorageForTests(customStorage)

    openPeerThreadViewer({
      environmentId: 'env-del-race',
      threadId: 'thread-del-race',
    })
    await removePeerThreadSnapshot('env-del-race', 'thread-del-race')

    delayedLoad.resolve({
      environmentId: 'env-del-race',
      threadId: 'thread-del-race',
      title: 'Zombie Thread',
      messages: [{ id: 'm-z', role: 'assistant', content: 'Should not resurrect' }],
      hasMoreHistory: false,
      nextCursor: null,
      cachedAt: Date.now() - 10_000,
    })
    await Promise.resolve()

    expect(getPeerThreadCachedSnapshot()).toBeNull()
  })

  it('preserves cached/loaded messages on title-only snapshot and keeps messagesRef synced before immediate stream events', async () => {
    await savePeerThreadSnapshot({
      environmentId: 'env-sync',
      threadId: 'thread-sync',
      title: 'Initial Cached Title',
      messages: [{ id: 'm-0', role: 'assistant', content: 'Persisted baseline message' }],
    })
    resetPeerThreadViewerStoreForTests({ keepStorage: true })

    let emitEvent!: (event: PeerThreadStreamEventPayload) => void
    const historyDeferred = deferred<Awaited<ReturnType<typeof peerThreadRelayApi.history>>>()

    vi.spyOn(peerThreadRelayApi, 'history').mockReturnValue(historyDeferred.promise)
    vi.spyOn(peerThreadRelayApi, 'onStreamEvent').mockImplementation(async (listener) => {
      emitEvent = listener
      return () => {}
    })
    vi.spyOn(peerThreadRelayApi, 'subscribe').mockResolvedValue({
      subscriptionId: 'sub-sync',
      label: 'Remote Sync',
      snapshot: {
        threadId: 'thread-sync',
        title: 'Initial Cached Title',
        messages: [],
      },
    })
    vi.spyOn(peerThreadRelayApi, 'unsubscribe').mockResolvedValue({ stopped: true })

    openPeerThreadViewer({ environmentId: 'env-sync', threadId: 'thread-sync' })
    render(<PeerThreadViewerDrawer lang="en" />)

    expect(await screen.findByText('Persisted baseline message')).toBeInTheDocument()

    // 1. Title-only snapshot (empty messages) before history resolves must NOT wipe cached messages
    await act(async () => {
      emitEvent({
        subscriptionId: 'sub-sync',
        environmentId: 'env-sync',
        threadId: 'thread-sync',
        item: {
          kind: 'snapshot',
          snapshot: { threadId: 'thread-sync', title: 'Renamed Title', messages: [] },
        },
      })
    })
    expect(screen.getByText('Persisted baseline message')).toBeInTheDocument()
    const storage = createBrowserEnvironmentCacheStorage()
    const afterTitleOnly = await storage.loadThread<CachedPeerThreadSnapshot>(
      'env-sync',
      'thread-sync',
    )
    expect(afterTitleOnly?.messages.map((m) => m.content)).toEqual(['Persisted baseline message'])

    // 2. Snapshot with messages immediately followed (same synchronous tick) by an event message
    // must keep BOTH messages without dropping the snapshot due to stale messagesRef.
    await act(async () => {
      emitEvent({
        subscriptionId: 'sub-sync',
        environmentId: 'env-sync',
        threadId: 'thread-sync',
        item: {
          kind: 'snapshot',
          snapshot: {
            threadId: 'thread-sync',
            title: 'Snapshot Title',
            messages: [{ id: 'm-1', role: 'assistant', content: 'Snapshot message 1' }],
          },
        },
      })
      emitEvent({
        subscriptionId: 'sub-sync',
        environmentId: 'env-sync',
        threadId: 'thread-sync',
        item: {
          kind: 'event',
          message: { id: 'm-2', role: 'assistant', content: 'Follow-up message 2' },
        },
      })
    })

    expect(await screen.findByText('Snapshot message 1')).toBeInTheDocument()
    const articles = screen.getAllByRole('article').map((el) => el.textContent ?? '')
    expect(articles).toEqual([
      expect.stringContaining('Snapshot message 1'),
      expect.stringContaining('Follow-up message 2'),
    ])

    // 3. Title-only snapshot AFTER live messages loaded updates title while keeping live messages
    await act(async () => {
      emitEvent({
        subscriptionId: 'sub-sync',
        environmentId: 'env-sync',
        threadId: 'thread-sync',
        item: {
          kind: 'snapshot',
          snapshot: { threadId: 'thread-sync', title: 'Final Title', messages: [] },
        },
      })
    })
    const storedFinal = await storage.loadThread<CachedPeerThreadSnapshot>(
      'env-sync',
      'thread-sync',
    )
    expect(storedFinal?.title).toBe('Final Title')
    expect(storedFinal?.messages.map((m) => m.content)).toEqual([
      'Snapshot message 1',
      'Follow-up message 2',
    ])
  })

  it('resets reconnect state on target switch and prevents stale initial history from overwriting newer subscribe snapshot', async () => {
    let emitEvent!: (event: PeerThreadStreamEventPayload) => void
    const historyA = deferred<Awaited<ReturnType<typeof peerThreadRelayApi.history>>>()
    const historyB = deferred<Awaited<ReturnType<typeof peerThreadRelayApi.history>>>()
    const historyAReturn = deferred<Awaited<ReturnType<typeof peerThreadRelayApi.history>>>()
    const historySpy = vi.spyOn(peerThreadRelayApi, 'history')
      .mockReturnValueOnce(historyA.promise)
      .mockReturnValueOnce(historyB.promise)
      .mockReturnValueOnce(historyAReturn.promise)
    vi.spyOn(peerThreadRelayApi, 'onStreamEvent').mockImplementation(async (listener) => {
      emitEvent = listener
      return () => {}
    })
    vi.spyOn(peerThreadRelayApi, 'subscribe')
      .mockResolvedValueOnce({
        subscriptionId: 'sub-a-1',
        label: 'Remote A',
        snapshot: {
          threadId: 'thread-a',
          title: 'Thread A',
          messages: [{ id: 'a-live', role: 'assistant', content: 'Newer A from subscribe' }],
        },
      })
      .mockResolvedValueOnce({
        subscriptionId: 'sub-a-2',
        label: 'Remote A',
        snapshot: { threadId: 'thread-a', title: 'Thread A', messages: [] },
      })
      .mockResolvedValueOnce({
        subscriptionId: 'sub-b-1',
        label: 'Remote B',
        snapshot: { threadId: 'thread-b', title: 'Thread B', messages: [] },
      })
      .mockResolvedValueOnce({
        subscriptionId: 'sub-a-3',
        label: 'Remote A',
        snapshot: { threadId: 'thread-a', title: 'Thread A', messages: [] },
      })
    vi.spyOn(peerThreadRelayApi, 'unsubscribe').mockResolvedValue({ stopped: true })

    openPeerThreadViewer({ environmentId: 'env-1', threadId: 'thread-a' })
    render(<PeerThreadViewerDrawer lang="en" />)

    // Subscribe resolved first with newer message; late initial historyA must NOT overwrite it
    expect(await screen.findByText('Newer A from subscribe')).toBeInTheDocument()
    await act(async () => {
      historyA.resolve({
        threadId: 'thread-a',
        messages: [{ id: 'a-stale', role: 'assistant', content: 'Stale A from history' }],
        hasMore: false,
        nextCursor: null,
      })
    })
    expect(screen.getByText('Newer A from subscribe')).toBeInTheDocument()
    expect(screen.queryByText('Stale A from history')).not.toBeInTheDocument()

    // Trigger a live entry + manual reconnect (reconnectNonce > 0) on thread A
    await act(async () => {
      emitEvent({
        subscriptionId: 'sub-a-1',
        environmentId: 'env-1',
        threadId: 'thread-a',
        item: { kind: 'delta', seq: 1, delta: 'delta-from-a' },
      })
    })
    fireEvent.click(await screen.findByRole('button', { name: 'Resubscribe' }))
    await waitFor(() => expect(peerThreadRelayApi.subscribe).toHaveBeenCalledTimes(2))

    // Switch to thread B: reconnectNonce must reset to 0, old messages/deltas cleared, and historyB fetched
    act(() => {
      openPeerThreadViewer({ environmentId: 'env-1', threadId: 'thread-b' })
    })
    await waitFor(() => expect(historySpy).toHaveBeenCalledTimes(2))
    expect(screen.queryByText('Newer A from subscribe')).not.toBeInTheDocument()
    expect(screen.queryByText('delta-from-a')).not.toBeInTheDocument()

    await act(async () => {
      historyB.resolve({
        threadId: 'thread-b',
        messages: [{ id: 'b-1', role: 'assistant', content: 'Fresh B history' }],
        hasMore: false,
        nextCursor: null,
      })
    })
    expect(await screen.findByText('Fresh B history')).toBeInTheDocument()

    // Switch back to thread A without reconnecting on B (A -> reconnect -> B -> A):
    // reconnectState must have been cleared on switch to B so A resets to nonce 0, clears B's messages, and fetches fresh history.
    act(() => {
      openPeerThreadViewer({ environmentId: 'env-1', threadId: 'thread-a' })
    })
    await waitFor(() => expect(historySpy).toHaveBeenCalledTimes(3))
    expect(screen.queryByText('Fresh B history')).not.toBeInTheDocument()

    await act(async () => {
      historyAReturn.resolve({
        threadId: 'thread-a',
        messages: [{ id: 'a-return', role: 'assistant', content: 'Fresh A on return' }],
        hasMore: false,
        nextCursor: null,
      })
    })
    expect(await screen.findByText('Fresh A on return')).toBeInTheDocument()
  })

  it('cleans up stream listener on mid-flight unmount or subscribe error, dismisses on Escape, and avoids double error notifications', async () => {
    const unlistenInFlight = vi.fn()
    const listenDeferred = deferred<() => void>()
    const unlistenOnFail = vi.fn()
    vi.spyOn(peerThreadRelayApi, 'history').mockResolvedValue({
      threadId: 't-1',
      messages: [],
      hasMore: false,
      nextCursor: null,
    })
    vi.spyOn(peerThreadRelayApi, 'onStreamEvent')
      .mockReturnValueOnce(listenDeferred.promise)
      .mockResolvedValueOnce(unlistenOnFail)
    const subscribeSpy = vi.spyOn(peerThreadRelayApi, 'subscribe')
      .mockRejectedValueOnce(new Error('subscribe boom'))
    vi.spyOn(peerThreadRelayApi, 'unsubscribe').mockResolvedValue({ stopped: true })

    // 1. Unmount while onStreamEvent is still pending -> late unlisten invoked and subscribe never called
    openPeerThreadViewer({ environmentId: 'env-1', threadId: 't-1' })
    const first = render(<PeerThreadViewerDrawer lang="en" />)
    first.unmount()
    await act(async () => { listenDeferred.resolve(unlistenInFlight) })
    expect(unlistenInFlight).toHaveBeenCalledTimes(1)
    expect(subscribeSpy).not.toHaveBeenCalled()

    // 2. Subscribe failure immediately cleans up unlistenStream
    openPeerThreadViewer({ environmentId: 'env-1', threadId: 't-2' })
    const notifySpy = vi.spyOn(appNoticeStore, 'notifyError')
    vi.spyOn(peerLinksApi, 'mintClientPairing').mockRejectedValueOnce(new Error('pairing denied'))
    render(<><PeerThreadViewerDrawer lang="en" /><AppNoticeHost lang="en" /></>)
    await waitFor(() => expect(unlistenOnFail).toHaveBeenCalledTimes(1))

    // 3. Connect-to-interact error calls notifyError once without also overwriting errorMessage ErrorNotice
    notifySpy.mockClear()
    fireEvent.click(screen.getByTestId('peer-thread-connect-interact-btn'))
    await waitFor(() => expect(notifySpy).toHaveBeenCalledTimes(1))
    expect(notifySpy).toHaveBeenCalledWith('pairing denied')
    expect(screen.queryAllByText('pairing denied')).toHaveLength(1)

    // 4. Escape dismisses the drawer
    fireEvent.keyDown(document, { key: 'Escape' })
    await waitFor(() => expect(screen.queryByTestId('peer-thread-viewer-drawer')).toBeNull())
  })
})
