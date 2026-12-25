import { act, cleanup, renderHook, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ConnectionTransientError, getSharedEnvironmentRegistry, type EnvironmentSupervisor } from '../../environment-runtime/public/index'
import { selectEnvironmentView } from '../../api/environmentView'
import type { DockFsListResult } from '../../api/dockContracts'
import { flattenTreeRows } from './fileTreeModel'
import { useFileTree } from './useFileTree'

const mocks = vi.hoisted(() => ({ available: true, fsList: vi.fn(), fsSearch: vi.fn(), fsDelete: vi.fn(), fsMove: vi.fn() }))
vi.mock('./api', () => ({ dockApi: mocks }))
vi.mock('./workspaceActivity', () => ({
  workspaceActivity: { isAvailable: () => mocks.available, subscribe: () => () => {} },
}))

const expandedPaths = new Set(['samples', 'samples/group-a'])
function listing(path: string, leaf = 'case-001.md'): DockFsListResult {
  return {
    entries: path === '' ? [{ path: 'samples', kind: 'dir', hidden: false }]
      : path === 'samples' ? [{ path: 'samples/group-a', kind: 'dir', hidden: false }]
        : [{ path: `samples/group-a/${leaf}`, kind: 'file', hidden: false }],
    hasMore: false,
  }
}

beforeEach(() => {
  vi.resetAllMocks()
  mocks.fsList.mockImplementation(async (_workdir: string, path: string) => listing(path))
})
afterEach(cleanup)

describe('restored file tree expansion', () => {
  it('loads nested remembered directories when the panel opens, without requiring another click', async () => {
    const { result, rerender } = renderHook(({ active }) => useFileTree({
      workdir: '/test', active, showHidden: false, expandedPaths,
    }), { initialProps: { active: false } })
    expect(mocks.fsList).not.toHaveBeenCalled()
    rerender({ active: true })
    await waitFor(() => expect(flattenTreeRows(result.current.nodes, expandedPaths).map(row => row.path))
      .toContain('samples/group-a/case-001.md'))
    rerender({ active: false })
    rerender({ active: true })
    expect(mocks.fsList).toHaveBeenCalledTimes(3)
  })

  it('keeps failed restoration visible for explicit retry instead of repeatedly requesting it', async () => {
    mocks.fsList.mockImplementation(async (_workdir: string, path: string) => {
      if (path === 'samples/group-a') throw new Error('temporary read failure')
      return listing(path)
    })
    const { result, rerender } = renderHook(() => useFileTree({
      workdir: '/test', active: true, showHidden: false, expandedPaths,
    }))
    await waitFor(() => expect(result.current.nodes['samples/group-a']?.error).toBe('temporary read failure'))
    expect(flattenTreeRows(result.current.nodes, expandedPaths)).toContainEqual({
      type: 'error', path: 'samples/group-a', depth: 2,
    })
    rerender()
    expect(mocks.fsList).toHaveBeenCalledTimes(3)
    mocks.fsList.mockImplementation(async (_workdir: string, path: string) => listing(path))
    await act(async () => result.current.loadChildren('samples/group-a', { force: true }))
    expect(result.current.nodes['samples/group-a/case-001.md']).toBeDefined()
  })

  it('does not restore a remembered descendant while its parent is collapsed', async () => {
    const { result, rerender } = renderHook(({ expanded }) => useFileTree({
      workdir: '/test', active: true, showHidden: false, expandedPaths: expanded,
    }), { initialProps: { expanded: new Set(['samples']) } })
    await waitFor(() => expect(result.current.nodes['samples/group-a']).toBeDefined())
    rerender({ expanded: new Set(['samples/group-a']) })
    expect(flattenTreeRows(result.current.nodes, new Set(['samples/group-a'])).map(row => row.path))
      .toEqual(['samples'])
    expect(mocks.fsList).toHaveBeenCalledTimes(2)
  })

  it('discards a late directory listing after switching workdirs and restores the new tree', async () => {
    let resolveOld!: (value: DockFsListResult) => void
    mocks.fsList.mockImplementation(async (workdir: string, path: string) => {
      if (workdir === '/old' && path === 'samples/group-a') {
        return new Promise<DockFsListResult>(resolve => { resolveOld = resolve })
      }
      return listing(path, 'new.md')
    })
    const { result, rerender } = renderHook(({ workdir }) => useFileTree({
      workdir, active: true, showHidden: false, expandedPaths,
    }), { initialProps: { workdir: '/old' } })
    await waitFor(() => expect(result.current.nodes['samples/group-a']?.loading).toBe(true))
    rerender({ workdir: '/new' })
    await waitFor(() => expect(result.current.nodes['samples/group-a/new.md']).toBeDefined())
    await act(async () => resolveOld(listing('samples/group-a', 'old.md')))
    expect(result.current.nodes['samples/group-a/old.md']).toBeUndefined()
    expect(result.current.nodes['samples/group-a/new.md']).toBeDefined()
  })

  it.each(['hidden filter', 'workdir round trip'])('isolates pending requests across a %s reset', async (reset) => {
    const pending: Array<(value: DockFsListResult) => void> = []
    mocks.fsList.mockImplementation(async (workdir: string, path: string) => {
      if (workdir === '/other') return { entries: [], hasMore: false }
      if (path === 'samples/group-a') {
        return new Promise<DockFsListResult>(resolve => { pending.push(resolve) })
      }
      return listing(path)
    })
    const { result, rerender } = renderHook(({ workdir, showHidden }) => useFileTree({
      workdir, showHidden, active: true, expandedPaths,
    }), { initialProps: { workdir: '/test', showHidden: true } })
    await waitFor(() => expect(pending).toHaveLength(1))
    if (reset === 'hidden filter') rerender({ workdir: '/test', showHidden: false })
    else {
      rerender({ workdir: '/other', showHidden: true })
      rerender({ workdir: '/test', showHidden: true })
    }
    await waitFor(() => expect(pending).toHaveLength(2))
    await act(async () => pending[0]({
      entries: [{ path: 'samples/group-a/.stale', kind: 'file', hidden: true }], hasMore: false,
    }))
    expect(result.current.nodes['samples/group-a/.stale']).toBeUndefined()
    // The stale finally must not unlock the newer request for the same directory.
    act(() => { void result.current.loadChildren('samples/group-a', { force: true }) })
    expect(pending).toHaveLength(2)
    await act(async () => pending[1](listing('samples/group-a', 'current.md')))
    expect(result.current.nodes['samples/group-a/current.md']).toBeDefined()
    expect(result.current.nodes['samples/group-a/.stale']).toBeUndefined()
  })
})


describe('file search request ownership', () => {
  afterEach(() => vi.useRealTimers())

  it.each(['clear', 'new query', 'hidden filter', 'workdir round trip'])(
    'discards a late result after %s', async (change) => {
      vi.useFakeTimers()
      const pending: Array<(value: { entries: Array<{ path: string; kind: string; hidden: boolean }>; truncated: boolean }) => void> = []
      mocks.fsSearch.mockImplementation(() => new Promise(resolve => { pending.push(resolve) }))
      const { result, rerender } = renderHook(({ workdir, showHidden }) => useFileTree({
        workdir, showHidden, active: true, expandedPaths: new Set<string>(),
      }), { initialProps: { workdir: '/test', showHidden: false } })
      act(() => result.current.setSearchQuery('old'))
      await act(async () => { await vi.advanceTimersByTimeAsync(180) })
      expect(pending).toHaveLength(1)
      if (change === 'clear') act(() => result.current.setSearchQuery(''))
      if (change === 'new query') act(() => result.current.setSearchQuery('new'))
      if (change === 'hidden filter') rerender({ workdir: '/test', showHidden: true })
      if (change === 'workdir round trip') {
        rerender({ workdir: '/other', showHidden: false })
        rerender({ workdir: '/test', showHidden: false })
      }
      await act(async () => pending[0]({ entries: [{ path: 'old.txt', kind: 'file', hidden: false }], truncated: false }))
      expect(result.current.searchResults).toBeNull()
      if (change === 'new query' || change === 'hidden filter') {
        await act(async () => { await vi.advanceTimersByTimeAsync(180) })
        expect(pending).toHaveLength(2)
        await act(async () => pending[1]({ entries: [{ path: 'current.txt', kind: 'file', hidden: false }], truncated: false }))
        expect(result.current.searchResults?.[0].path).toBe('current.txt')
      }
    },
  )
})

describe('file mutation ownership', () => {
  afterEach(() => selectEnvironmentView('', true))
  it.each(['device', 'repository', 'unmount'])('stops a pending batch when the %s changes', async change => {
    selectEnvironmentView('A', true)
    const { result, rerender, unmount } = renderHook(({ workdir }) => useFileTree({
      workdir, active: false, showHidden: false, expandedPaths: new Set<string>(),
    }), { initialProps: { workdir: '/same' } })
    let release!: () => void
    mocks.fsDelete.mockImplementationOnce(() => new Promise<void>(resolve => { release = resolve }))
    const original = result.current
    const batch = (async () => {
      await original.deleteEntry('one.txt')
      await original.deleteEntry('two.txt')
    })()
    if (change === 'repository') rerender({ workdir: '/other' })
    if (change === 'device') act(() => selectEnvironmentView('B'))
    if (change === 'unmount') unmount()
    release()
    await expect(batch).rejects.toMatchObject({ name: 'AbortError' })
    expect(mocks.fsDelete.mock.calls).toEqual([['/same', 'one.txt']])
    expect(mocks.fsList).not.toHaveBeenCalled()
    await expect(original.moveEntry('old.txt', 'dir')).rejects.toMatchObject({ name: 'AbortError' })
    expect(mocks.fsMove).not.toHaveBeenCalled()
  })
})

describe('remote directory traffic', () => {
  afterEach(() => {
    cleanup()
    vi.useRealTimers()
    mocks.available = true
    selectEnvironmentView('', true)
  })

  it('retries an interrupted remote directory read once without showing a failed or empty listing', async () => {
    selectEnvironmentView('win', false, {})
    vi.useFakeTimers()
    mocks.fsList.mockRejectedValueOnce(new ConnectionTransientError({ reason: 'transport', detail: 'reset' }))
    const { result } = renderHook(() => useFileTree({
      active: true, workdir: 'C:/Read', showHidden: false, expandedPaths: new Set<string>(),
    }))
    await act(async () => {})
    expect(result.current.nodes[''].loading).toBe(true)
    await act(async () => { await vi.advanceTimersByTimeAsync(1000) })
    expect(mocks.fsList).toHaveBeenCalledTimes(2)
    expect(result.current.nodes.samples.kind).toBe('dir')
  })

  it.each([true, false])('backs off after unchanged listings and stops polling a hidden pane, batch = %s', async supported => {
    selectEnvironmentView('win', false, {})
    mocks.available = false
    vi.useFakeTimers()
    const dirs = new Set(Array.from({ length: 10 }, (_, i) => 'D' + i))
    let inFlight = 0
    let peak = 0
    mocks.fsList.mockImplementation(async (_root, path, _limit, _hidden, requested?: string[]) => {
      peak = Math.max(peak, ++inFlight)
      await Promise.resolve()
      inFlight--
      return {
        entries: path ? [] : [...dirs].map(path => ({ path, kind: 'dir', hidden: false })),
        expanded: supported ? requested?.map(path => ({ path, entries: [], hasMore: false })) : undefined,
      }
    })
    const { rerender } = renderHook(({ active }) => useFileTree({
      active, workdir: 'C:/Atlas', showHidden: false, expandedPaths: dirs,
    }), { initialProps: { active: true } })
    await act(async () => {})
    const reads = supported ? 1 : 11
    expect(mocks.fsList).toHaveBeenCalledTimes(reads)
    expect(peak).toBe(supported ? 1 : 2)
    mocks.fsList.mockClear()
    await act(async () => { await vi.advanceTimersByTimeAsync(60_000) })
    expect(mocks.fsList).toHaveBeenCalledTimes(2 * reads)
    rerender({ active: false })
    await act(async () => { await vi.advanceTimersByTimeAsync(90_000) })
    expect(mocks.fsList).toHaveBeenCalledTimes(2 * reads)
    rerender({ active: true })
    await act(async () => {})
    expect(mocks.fsList).toHaveBeenCalledTimes(3 * reads)
    expect(peak).toBe(supported ? 1 : 2)
  })
})

it('previews a returning tree only for the same connection, root and hidden filter', async () => {
  const win = {}
  const options = { workdir: '/atlas', active: true, showHidden: false, expandedPaths }
  selectEnvironmentView('win', false, win)
  try {
    const first = renderHook(() => useFileTree(options))
    await waitFor(() => expect(first.result.current.nodes['samples/group-a/case-001.md']).toBeDefined())
    first.unmount()
    mocks.fsList.mockImplementation(() => new Promise(() => {}))
    selectEnvironmentView('mac', true, {})
    const mac = renderHook(() => useFileTree(options))
    expect(mac.result.current.nodes.samples).toBeUndefined()
    mac.unmount()
    selectEnvironmentView('win', false, win)
    const back = renderHook(() => useFileTree(options))
    expect(back.result.current.nodes['samples/group-a/case-001.md']).toBeDefined()
    act(() => selectEnvironmentView('win', false, {}))
    expect(back.result.current.nodes.samples).toBeUndefined()
  } finally {
    cleanup()
    selectEnvironmentView('', true)
  }
})

it('rechecks a directory once when two writes finish during a read, and removes denied listings', async () => {
  const { result } = renderHook(() => useFileTree({
    workdir: '/test', active: true, showHidden: false, expandedPaths: new Set<string>(),
  }))
  await waitFor(() => expect(result.current.nodes.samples).toBeDefined())
  let release!: (value: DockFsListResult) => void
  mocks.fsList.mockClear().mockImplementationOnce(() => new Promise(resolve => { release = resolve }))
  await act(async () => {
    const first = result.current.refreshVisible()
    const writes = ['a', 'b'].map(path => result.current.deleteEntry(path))
    await Promise.resolve()
    expect(mocks.fsList).toHaveBeenCalledTimes(1)
    release(listing(''))
    await Promise.all([first, ...writes])
  })
  expect(mocks.fsList).toHaveBeenCalledTimes(2)
  mocks.fsList.mockRejectedValueOnce(new Error('denied'))
  await act(() => result.current.refreshVisible())
  expect(result.current.nodes.samples).toBeUndefined()
  expect(result.current.nodes[''].error).toBe('denied')
})

describe('remote expanded directory reads', () => {
  const paths = ['src', 'src/chat', 'src/chat/dock']
  const expanded = new Set([...paths].reverse())
  const tree = (path: string) => {
    const child = paths[paths.indexOf(path) + 1]
    return { entries: [{ path: child ?? 'src/chat/dock/index.ts', kind: child ? 'dir' : 'file', hidden: false }], hasMore: false }
  }
  beforeEach(() => {
    mocks.available = false
    selectEnvironmentView('win', false, {})
    vi.useFakeTimers()
  })
  afterEach(() => {
    cleanup()
    vi.useRealTimers()
    mocks.available = true
    selectEnvironmentView('', true)
  })

  it.each([true, false])('restores three levels with 150 ms latency, host batch support = %s', async supported => {
    mocks.fsList.mockImplementation(async (_workdir, path, _limit, _hidden, requested?: string[]) => {
      await new Promise(resolve => setTimeout(resolve, 150))
      return supported && requested?.length
        ? { ...tree(path), expanded: requested.map(path => ({ path, ...tree(path) })) }
        : tree(path)
    })
    const { result } = renderHook(() => useFileTree({ workdir: 'C:/A', active: true, showHidden: false, expandedPaths: expanded }))
    for (let i = 0; i < (supported ? 1 : 4); i++) {
      await act(async () => { await vi.advanceTimersByTimeAsync(150) })
    }
    expect(result.current.nodes['src/chat/dock/index.ts']).toBeDefined()
    expect(mocks.fsList).toHaveBeenCalledTimes(supported ? 1 : 4)
    expect(mocks.fsList.mock.calls[0][4]).toEqual(paths)
    mocks.fsList.mockClear()
    await act(async () => { await vi.advanceTimersByTimeAsync(60_000) })
    expect(mocks.fsList).toHaveBeenCalledTimes(supported ? 2 : 8)
  })

  it('does not restore a deleted file from an older expanded response', async () => {
    const batch = { ...tree(''), expanded: paths.map(path => ({ path, ...tree(path) })) }
    const file = 'src/chat/dock/index.ts'
    let release!: () => void
    mocks.fsList.mockResolvedValueOnce(batch)
      .mockImplementationOnce(() => new Promise(resolve => { release = () => resolve(batch) }))
      .mockImplementation(async (_wd, path) => path === 'src/chat/dock' ? { entries: [], hasMore: false } : tree(path))
    mocks.fsDelete.mockResolvedValue(undefined)
    const visible: boolean[] = []
    const { result } = renderHook(() => {
      const state = useFileTree({ workdir: 'C:/A', active: true, showHidden: false, expandedPaths: expanded })
      visible.push(!!state.nodes[file])
      return state
    })
    await act(async () => {})
    expect(result.current.nodes[file]).toBeDefined()
    const refresh = result.current.refreshVisible()
    await act(async () => { await result.current.deleteEntry(file) })
    expect(result.current.nodes[file]).toBeUndefined()
    visible.length = 0
    await act(async () => { release(); await refresh })
    expect(visible).not.toContain(true)
    expect(result.current.nodes[file]).toBeUndefined()
  })

  it('only reads the missing branch after a partial response, never a collapsed or unrelated path', async () => {
    mocks.fsList.mockImplementation(async (_wd, path) => path ? tree(path) : {
      ...tree(''), expanded: [{ path: 'src', ...tree('src') }, { path: 'src/chat/dock', ...tree('src/chat/dock') }],
    })
    const { result } = renderHook(() => useFileTree({
      workdir: 'C:/A', active: true, showHidden: false, expandedPaths: new Set(['src', 'src/chat', 'closed/sub']),
    }))
    await act(async () => {})
    expect(mocks.fsList.mock.calls.map(call => call[1])).toEqual(['', 'src/chat'])
    expect(mocks.fsList.mock.calls[0][4]).toEqual(['src', 'src/chat'])
    expect(result.current.nodes['src/chat/dock']?.loaded).toBe(false)
  })
})

describe('remote foreground subscriptions', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    mocks.available = false
  })
  afterEach(() => {
    cleanup()
    vi.restoreAllMocks()
    vi.useRealTimers()
    mocks.available = true
    selectEnvironmentView('', true)
  })
  function connect(supported = true) {
    const registry = getSharedEnvironmentRegistry()
    const sent: Array<Record<string, unknown>> = []
    let receive!: (frame: Record<string, unknown>) => void
    const detach = vi.fn()
    const session = {
      ready: Promise.resolve({ workspaceWatch: supported }),
      prepared: { environmentId: 'win' },
      sendFrame(frame: Record<string, unknown>) { sent.push(frame) },
      subscribeFrames(listener: typeof receive) { receive = listener; return detach },
    }
    vi.spyOn(registry, 'getSnapshot').mockReturnValue({ ...registry.getSnapshot(), defaultEnvironmentId: 'win' })
    vi.spyOn(registry, 'getSupervisor').mockReturnValue({ getSession: () => session } as unknown as EnvironmentSupervisor)
    selectEnvironmentView('win', false, session)
    return {
      sent, detach, signal: (state: string, id = sent[0].id) => receive({ type: 'workspace_activity', state, id }),
    }
  }
  const options = { workdir: 'C:/A', active: true, showHidden: false, expandedPaths: new Set<string>() }

  it('reconciles after ready, stops idle polling and refreshes on changes until the pane closes', async () => {
    const { sent, detach, signal } = connect()
    const view = renderHook(({ active }) => useFileTree({ ...options, active }), { initialProps: { active: true } })
    await act(async () => {})
    expect(sent).toEqual([{ type: 'workspace_watch', id: expect.any(Number), workdir: 'C:/A', paths: [] }])
    expect(mocks.fsList).toHaveBeenCalledOnce()
    await act(async () => signal('ready'))
    expect(mocks.fsList).toHaveBeenCalledTimes(2)
    mocks.fsList.mockClear()
    await act(async () => { await vi.advanceTimersByTimeAsync(120_000) })
    expect(mocks.fsList).not.toHaveBeenCalled()
    await act(async () => signal('changed', -1))
    expect(mocks.fsList).not.toHaveBeenCalled()
    await act(async () => signal('changed'))
    expect(mocks.fsList).toHaveBeenCalledOnce()
    view.rerender({ active: false })
    expect(detach).toHaveBeenCalledOnce()
    expect(sent.at(-1)).toEqual({ type: 'workspace_unwatch' })
    await act(async () => { signal('changed'); await vi.advanceTimersByTimeAsync(90_000) })
    expect(mocks.fsList).toHaveBeenCalledOnce()
  })

  it('replaces the watch after an expanded directory disappears and rejects its old events', async () => {
    const { sent, signal } = connect()
    const paths = new Set(['samples'])
    renderHook(() => useFileTree({ ...options, expandedPaths: paths }))
    await act(async () => {})
    expect(sent[0].paths).toEqual(['samples'])
    await act(async () => signal('ready'))
    mocks.fsList.mockResolvedValue({ entries: [], hasMore: false })
    await act(async () => signal('changed'))
    expect(sent.map(frame => frame.type)).toEqual(['workspace_watch', 'workspace_unwatch', 'workspace_watch'])
    expect(sent[2].paths).toEqual([])
    await act(async () => signal('ready', sent[2].id))
    mocks.fsList.mockClear()
    await act(async () => signal('changed', sent[0].id))
    expect(mocks.fsList).not.toHaveBeenCalled()
    await act(async () => signal('changed', sent[2].id))
    expect(mocks.fsList).toHaveBeenCalledOnce()
  })

  it('drops the old socket before switching to a different device with the same workdir', async () => {
    const { sent, signal } = connect()
    renderHook(() => useFileTree(options))
    await act(async () => {})
    await act(async () => signal('ready'))
    await act(async () => selectEnvironmentView('second', false, {}))
    expect(sent.at(-1)).toEqual({ type: 'workspace_unwatch' })
    mocks.fsList.mockClear()
    await act(async () => signal('changed'))
    expect(mocks.fsList).not.toHaveBeenCalled()
  })

  it('coalesces a burst during a slow response to one trailing read', async () => {
    const { signal } = connect()
    renderHook(() => useFileTree(options))
    await act(async () => {})
    await act(async () => signal('ready'))
    mocks.fsList.mockClear()
    let finish!: () => void
    mocks.fsList.mockImplementationOnce(() => new Promise(resolve => { finish = () => resolve(listing('')) }))
    await act(async () => { for (let i = 0; i < 30; i++) signal('changed') })
    expect(mocks.fsList).toHaveBeenCalledOnce()
    await act(async () => finish())
    expect(mocks.fsList).toHaveBeenCalledTimes(2)
  })

  it.each(['old', 'timeout', 'lost'])('falls back to polling when watch support is %s', async mode => {
    const { sent, signal } = connect(mode !== 'old')
    renderHook(() => useFileTree(options))
    await act(async () => {})
    if (mode === 'lost') {
      await act(async () => signal('ready'))
      await act(async () => signal('unavailable'))
    }
    await act(async () => { await vi.advanceTimersByTimeAsync(5_000) })
    expect(sent.map(frame => frame.type)).toEqual(mode === 'old' ? [] : ['workspace_watch', 'workspace_unwatch'])
    mocks.fsList.mockClear()
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000) })
    expect(mocks.fsList).toHaveBeenCalledOnce()
  })
})
