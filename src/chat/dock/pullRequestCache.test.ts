// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { PullRequestDetail, PullRequestItem, PullRequestList } from '../../api/dockContracts'
import { resetClientCacheDbForTests } from '../../utils/clientCacheDb'
import {
  cacheKey,
  detailCacheKey,
  hydratePullRequestCache,
  readCache,
  readDetailCache,
  resetPullRequestCache,
  subscribePullRequestCache,
  writeCache,
  writeDetailCache,
} from './pullRequestCache'

function makePr(overrides: Partial<PullRequestItem> = {}): PullRequestItem {
  return {
    number: 42,
    title: 'Add client cache',
    url: 'https://github.com/o/r/pull/42',
    state: 'open',
    createdAt: '2026-11-01T00:00:00Z',
    updatedAt: '2026-11-02T00:00:00Z',
    additions: 12,
    deletions: 3,
    changedFiles: 2,
    headRef: 'feat/cache',
    baseRef: 'main',
    crossRepository: false,
    author: 'alice',
    authorAvatar: '',
    labels: [],
    comments: 0,
    checks: 'success',
    reviewDecision: 'approved',
    conflicting: false,
    reviewRequested: false,
    ...overrides,
  }
}

function makeList(overrides: Partial<PullRequestList> = {}): PullRequestList {
  return {
    status: 'ready',
    hint: '',
    viewer: 'alice',
    repository: 'o/r',
    repositoryUrl: 'https://github.com/o/r',
    defaultBranch: 'main',
    currentBranch: 'main',
    current: null,
    totalCount: 1,
    items: [makePr()],
    endCursor: null,
    hasMore: false,
    ...overrides,
  }
}

function makeDetail(overrides: Partial<PullRequestDetail> = {}): PullRequestDetail {
  return {
    number: 42,
    body: 'Detailed PR body',
    checks: [{ name: 'test', workflow: 'CI', status: 'success', url: '' }],
    reviews: [{ author: 'bob', state: 'approved' }],
    files: [{ path: 'src/utils/clientCacheDb.ts', additions: 100, deletions: 0 }],
    ...overrides,
  }
}

afterEach(() => {
  resetPullRequestCache()
  resetClientCacheDbForTests()
  vi.restoreAllMocks()
})

describe('pullRequestCache', () => {
  it('persists ready PR lists and detail snapshots without writing to localStorage', async () => {
    const setItem = vi.spyOn(window.localStorage, 'setItem')
    const listKey = cacheKey('/repo-a', 'open')
    const detailKey = detailCacheKey('/repo-a', 42, 'v1')
    const listAt = Date.now() - 60_000
    const detailAt = Date.now() - 30_000

    writeCache(listKey, makeList({ repository: 'o/repo-a' }), listAt)
    writeDetailCache(detailKey, makeDetail({ body: 'Cached body' }), detailAt)
    expect(setItem).not.toHaveBeenCalled()

    // Simulate restart keeping persisted store
    resetPullRequestCache({ keepStorage: true })
    await hydratePullRequestCache()

    expect(readCache(listKey)?.data.repository).toBe('o/repo-a')
    expect(readCache(listKey)?.at).toBe(listAt)
    expect(readDetailCache(detailKey)?.data.body).toBe('Cached body')
    expect(readDetailCache(detailKey)?.at).toBe(detailAt)
  })

  it('migrates legacy localStorage kivio-dock-pr-cache-v2 once and immediately removes it', async () => {
    const legacyKey = cacheKey('/repo-legacy', 'open')
    const legacyAt = Date.now() - 120_000
    const legacyPayload = [[legacyKey, { data: makeList({ repository: 'o/legacy' }), at: legacyAt }]]
    window.localStorage.setItem('kivio-dock-pr-cache-v2', JSON.stringify(legacyPayload))
    const setItem = vi.spyOn(window.localStorage, 'setItem')

    const hit = readCache(legacyKey)
    expect(hit?.data.repository).toBe('o/legacy')
    expect(window.localStorage.getItem('kivio-dock-pr-cache-v2')).toBeNull()
    expect(setItem).not.toHaveBeenCalled()

    // Survives another simulated restart purely from client cache storage
    resetPullRequestCache({ keepStorage: true })
    await hydratePullRequestCache()
    expect(readCache(legacyKey)?.data.repository).toBe('o/legacy')
    expect(window.localStorage.getItem('kivio-dock-pr-cache-v2')).toBeNull()
  })

  it('keeps non-ready statuses in memory only and discards expired persisted entries', async () => {
    const key = cacheKey('/repo-missing-gh', 'open')
    writeCache(key, makeList({ status: 'gh_missing', items: [], totalCount: 0 }))
    expect(readCache(key)?.data.status).toBe('gh_missing')

    const expiredKey = cacheKey('/repo-expired', 'open')
    writeCache(expiredKey, makeList({ repository: 'o/ancient' }), Date.now() - 31 * 24 * 60 * 60 * 1000)

    resetPullRequestCache({ keepStorage: true })
    await hydratePullRequestCache()
    expect(readCache(key)).toBeUndefined()
    expect(readCache(expiredKey)).toBeUndefined()
  })

  it('notifies subscribers on list and detail writes', () => {
    const listener = vi.fn()
    const unsub = subscribePullRequestCache(listener)
    try {
      writeCache(cacheKey('/repo-sub', 'open'), makeList())
      writeDetailCache(detailCacheKey('/repo-sub', 42), makeDetail())
      expect(listener).toHaveBeenCalledTimes(2)
    } finally {
      unsub()
    }
  })
})
