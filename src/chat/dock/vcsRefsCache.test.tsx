// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { GitBranchesResult, GitMutationResult } from '../../api/dockContracts'
import {
  createBrowserEnvironmentCacheStorage,
  type EnvironmentAuxiliaryCacheStorage,
} from '../../environment-runtime/public/index'
import { resetClientCacheDbForTests } from '../../utils/clientCacheDb'

const ipcMocks = vi.hoisted(() => ({
  invokeEntity: vi.fn(),
  listen: vi.fn(),
  environmentId: 'env-local',
}))

vi.mock('../../api/environmentIpc', () => ({
  invokeEntity: ipcMocks.invokeEntity,
  listen: ipcMocks.listen,
}))

vi.mock('../../api/environmentView', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../api/environmentView')>()),
  environmentView: () => ({ environmentId: ipcMocks.environmentId }),
  requireCurrentView: () => {},
}))

vi.mock('../utils', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../utils')>()),
  isTauriRuntime: () => true,
}))

vi.mock('./useDockCapabilities', () => ({
  isEmbeddedDock: () => true,
  useDockCapabilities: () => ({ gitWrite: true, pullRequestWrite: true, loading: false }),
}))

vi.mock('./useGitReview', () => ({
  useGitReview: () => ({
    status: {
      repoRoot: '/repo',
      head: 'main',
      upstream: 'origin/main',
      ahead: 0,
      behind: 0,
      stashCount: 0,
      entries: [],
      status: 'ready',
      error: null,
    },
    statusLoading: false,
    busy: false,
    viewError: null,
    mutationError: null,
    fileStats: {},
    fileDiff: null,
    fileDiffLoading: false,
    selectFileDiff: vi.fn(),
    runMutation: vi.fn().mockResolvedValue(undefined),
    refresh: vi.fn().mockResolvedValue(undefined),
    clearMutationError: vi.fn(),
  }),
}))

import { dockApi } from './api'
import { GitPanel } from './GitPanel'
import {
  invalidateVcsRefs,
  isGitBranchesResult,
  loadCachedVcsRefs,
  readCachedVcsRefs,
  resetVcsRefsCache,
  saveCachedVcsRefs,
  setVcsRefsCacheStorageForTests,
} from './vcsRefsCache'

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

const sampleBranches = (head = 'main', extra: string[] = ['feat/cache']): GitBranchesResult => ({
  branches: [
    { name: head, current: true, upstream: `origin/${head}`, ahead: 0, behind: 0 },
    ...extra.map((name) => ({ name, current: false, upstream: null, ahead: 0, behind: 0 })),
  ],
  remotes: ['origin'],
  remoteBranches: [{ name: `origin/${head}`, remote: 'origin' }],
  defaultBranch: 'main',
})

const okMutation = (head = 'main'): GitMutationResult => ({
  ok: true,
  state: {
    repoRoot: '/repo',
    head,
    upstream: null,
    ahead: 0,
    behind: 0,
    stashCount: 0,
    entries: [],
    status: 'ready',
    error: null,
  },
  stdout: '',
  stderr: '',
  message: '',
})

beforeEach(() => {
  ipcMocks.environmentId = 'env-local'
  ipcMocks.invokeEntity.mockReset()
  ipcMocks.listen.mockReset()
  setVcsRefsCacheStorageForTests(null)
  resetVcsRefsCache()
  resetClientCacheDbForTests()
})

afterEach(() => {
  cleanup()
  setVcsRefsCacheStorageForTests(null)
  resetVcsRefsCache()
  resetClientCacheDbForTests()
  vi.restoreAllMocks()
})

describe('vcsRefsCache and dockApi invalidation', () => {
  it('persists gitBranches results to IndexedDB and hydrates after simulated restart', async () => {
    ipcMocks.invokeEntity.mockResolvedValueOnce(sampleBranches('main', ['feat/a']))

    const live = await dockApi.gitBranches('/repo-main')
    expect(live.branches.map((b) => b.name)).toEqual(['main', 'feat/a'])
    expect(readCachedVcsRefs('/repo-main')?.branches.map((b) => b.name)).toEqual(['main', 'feat/a'])

    // Simulate restart (clear memory, keep persisted client cache storage)
    resetVcsRefsCache({ keepStorage: true })
    expect(readCachedVcsRefs('/repo-main')).toBeNull()

    const hydrated = await loadCachedVcsRefs('/repo-main')
    expect(hydrated?.branches.map((b) => b.name)).toEqual(['main', 'feat/a'])
    expect(readCachedVcsRefs('/repo-main')?.defaultBranch).toBe('main')
  })

  it('rejects corrupt persisted payloads cleanly via isGitBranchesResult validator', async () => {
    const storage = createBrowserEnvironmentCacheStorage()
    await storage.saveVcsRefs('env-local', '/repo-bad', { branches: 'corrupt' })
    expect(isGitBranchesResult({ branches: 'corrupt' })).toBe(false)
    expect(await loadCachedVcsRefs('/repo-bad')).toBeNull()
  })

  it.each([
    ['gitSwitchBranch', () => dockApi.gitSwitchBranch('/repo-a', 'feat/x')],
    ['gitCreateBranch', () => dockApi.gitCreateBranch('/repo-a', 'feat/new')],
    ['gitCommit', () => dockApi.gitCommit('/repo-a', 'feat: test')],
    ['gitPush', () => dockApi.gitPush('/repo-a')],
    ['gitPull', () => dockApi.gitPull('/repo-a')],
    ['gitPublish', () => dockApi.gitPublish('/repo-a', 'me/repo', true)],
    ['gitInit', () => dockApi.gitInit('/repo-a', 'main')],
    ['pullRequestCheckout', () => dockApi.pullRequestCheckout('/repo-a', 42)],
  ])('clears all vcs-refs for the active environment when %s succeeds without affecting other environments', async (_label, run) => {
    await saveCachedVcsRefs('/repo-a', sampleBranches('main'), { environmentId: 'env-local' })
    await saveCachedVcsRefs('/repo-a-worktree', sampleBranches('wt-1'), { environmentId: 'env-local' })
    await saveCachedVcsRefs('/repo-a', sampleBranches('remote-main'), { environmentId: 'env-remote' })

    ipcMocks.invokeEntity.mockResolvedValueOnce(okMutation('feat/x'))
    await run()

    resetVcsRefsCache({ keepStorage: true })
    expect(await loadCachedVcsRefs('/repo-a', 'env-local')).toBeNull()
    expect(await loadCachedVcsRefs('/repo-a-worktree', 'env-local')).toBeNull()
    expect((await loadCachedVcsRefs('/repo-a', 'env-remote'))?.branches[0]?.name).toBe('remote-main')
  })

  it('invalidates vcs-refs on pullRequestCreate and preserves cache when a mutation returns ok=false', async () => {
    await saveCachedVcsRefs('/repo-pr', sampleBranches('feat/pr'), { environmentId: 'env-local' })

    // Failed mutation must NOT wipe the cache
    ipcMocks.invokeEntity.mockResolvedValueOnce({ ...okMutation(), ok: false, message: 'rejected' })
    await dockApi.gitPush('/repo-pr')
    expect(readCachedVcsRefs('/repo-pr')?.branches[0]?.name).toBe('feat/pr')

    // pullRequestCreate pushes / creates remote refs and clears vcs-refs
    ipcMocks.invokeEntity.mockResolvedValueOnce({ url: 'https://github.com/o/r/pull/9' })
    await dockApi.pullRequestCreate('/repo-pr', {
      title: 'Add cache',
      body: '',
      base: 'main',
      draft: false,
    })
    resetVcsRefsCache({ keepStorage: true })
    expect(await loadCachedVcsRefs('/repo-pr')).toBeNull()
  })

  it('prevents an in-flight gitBranches response from repopulating cache after concurrent mutation invalidation', async () => {
    const staleBranches = deferred<GitBranchesResult>()
    ipcMocks.invokeEntity.mockImplementation((cmd: string) => {
      if (cmd === 'dock_git_branches') return staleBranches.promise
      if (cmd === 'dock_git_create_branch') return Promise.resolve(okMutation('feat/fresh'))
      return Promise.resolve(okMutation())
    })

    const branchesPromise = dockApi.gitBranches('/repo-race')
    await dockApi.gitCreateBranch('/repo-race', 'feat/fresh')

    staleBranches.resolve(sampleBranches('main', ['old-branch']))
    await branchesPromise

    expect(readCachedVcsRefs('/repo-race')).toBeNull()
    resetVcsRefsCache({ keepStorage: true })
    expect(await loadCachedVcsRefs('/repo-race')).toBeNull()
  })

  it('shows cached branches immediately in GitPanel while refreshing live, and ignores delayed stale hydration', async () => {
    const delayedCache = deferred<GitBranchesResult | null>()
    const liveBranches = deferred<GitBranchesResult>()

    const customStorage: EnvironmentAuxiliaryCacheStorage = {
      ...createBrowserEnvironmentCacheStorage(),
      loadVcsRefs: vi.fn(() => delayedCache.promise as Promise<never>),
      saveVcsRefs: vi.fn().mockResolvedValue(true),
      clearVcsRefs: vi.fn().mockResolvedValue(undefined),
    }
    setVcsRefsCacheStorageForTests(customStorage)
    ipcMocks.invokeEntity.mockReturnValueOnce(liveBranches.promise)

    render(<GitPanel workdir="/repo-ui" active lang="en" />)
    fireEvent.click(screen.getByRole('button', { name: /main/ }))

    // Live resolves BEFORE delayed IndexedDB hydration completes
    await act(async () => {
      liveBranches.resolve(sampleBranches('main', ['live-branch']))
    })
    expect(await screen.findByText('live-branch')).toBeInTheDocument()

    // Now delayed older hydration resolves — must NOT overwrite newer live state
    await act(async () => {
      delayedCache.resolve(sampleBranches('main', ['stale-cached-branch']))
    })
    await waitFor(() => {
      expect(screen.getByText('live-branch')).toBeInTheDocument()
      expect(screen.queryByText('stale-cached-branch')).not.toBeInTheDocument()
    })

    // Next reopen with warm cache renders cached branch immediately before live arrives
    await invalidateVcsRefs('env-local')
    setVcsRefsCacheStorageForTests(null)
    await saveCachedVcsRefs('/repo-ui', sampleBranches('main', ['warm-cached-branch']))
    const pendingLive = deferred<GitBranchesResult>()
    ipcMocks.invokeEntity.mockReturnValueOnce(pendingLive.promise)

    cleanup()
    render(<GitPanel workdir="/repo-ui" active lang="en" />)
    fireEvent.click(screen.getByRole('button', { name: /main/ }))
    expect(screen.getByText('warm-cached-branch')).toBeInTheDocument()

    await act(async () => {
      pendingLive.resolve(sampleBranches('main', ['refreshed-live-branch']))
    })
    expect(await screen.findByText('refreshed-live-branch')).toBeInTheDocument()
  })
})
