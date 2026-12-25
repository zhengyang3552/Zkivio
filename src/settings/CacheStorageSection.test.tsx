import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { CacheStorageSection } from './CacheStorageSection'
import type { CacheStorageSummary } from '../api/tauri'
import * as tauriApi from '../api/tauri'
import * as clientCacheDb from '../utils/clientCacheDb'
import * as appNoticeStore from '../components/appNoticeStore'

const POPULATED_HOST_SUMMARY: CacheStorageSummary = {
  totalBytes: 3072,
  totalFiles: 4,
  categories: [
    { id: 'external_cli', bytes: 1024, fileCount: 1 },
    { id: 'pull_requests', bytes: 512, fileCount: 1 },
    { id: 'workspace_board', bytes: 0, fileCount: 0 },
    { id: 'worktree_checkouts', bytes: 0, fileCount: 0 },
    { id: 'shell_env', bytes: 512, fileCount: 1 },
    { id: 'search_index', bytes: 1024, fileCount: 1 },
  ],
}

const EMPTY_HOST_SUMMARY: CacheStorageSummary = {
  totalBytes: 0,
  totalFiles: 0,
  categories: POPULATED_HOST_SUMMARY.categories.map((c) => ({ ...c, bytes: 0, fileCount: 0 })),
}

const POPULATED_CLIENT_SUMMARY: clientCacheDb.ClientCacheInspectionSummary = {
  totalBytes: 2048,
  stores: [
    { store: 'shell', count: 0, bytes: 0 },
    { store: 'thread', count: 2, bytes: 1536 },
    { store: 'server-config', count: 0, bytes: 0 },
    { store: 'vcs-refs', count: 1, bytes: 512 },
    { store: 'pull-request', count: 0, bytes: 0 },
    { store: 'project-favicon', count: 0, bytes: 0 },
    { store: 'composer-draft', count: 0, bytes: 0 },
  ],
}

const EMPTY_CLIENT_SUMMARY: clientCacheDb.ClientCacheInspectionSummary = {
  totalBytes: 0,
  stores: POPULATED_CLIENT_SUMMARY.stores.map((s) => ({ ...s, count: 0, bytes: 0 })),
}

describe('CacheStorageSection', () => {
  beforeEach(() => {
    vi.restoreAllMocks()
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('displays host disk and browser caches in desktop mode, supports refresh, and clears both', async () => {
    const user = userEvent.setup()
    const getHost = vi.spyOn(tauriApi.api, 'getCacheStorageSummary').mockResolvedValue(POPULATED_HOST_SUMMARY)
    const clearHost = vi.spyOn(tauriApi.api, 'clearAppCaches').mockResolvedValue(EMPTY_HOST_SUMMARY)
    const inspectClient = vi
      .spyOn(clientCacheDb, 'inspectClientCaches')
      .mockResolvedValueOnce(POPULATED_CLIENT_SUMMARY)
      .mockResolvedValueOnce(POPULATED_CLIENT_SUMMARY)
      .mockResolvedValueOnce(EMPTY_CLIENT_SUMMARY)
    const clearClient = vi.spyOn(clientCacheDb, 'clearAllClientCaches').mockResolvedValue(undefined)

    render(<CacheStorageSection lang="zh" hostCachesAvailable={true} />)

    expect(await screen.findByText(/总计 5\.0 KB/)).toBeInTheDocument()
    expect(screen.getByText('外部 CLI 探测缓存')).toBeInTheDocument()
    expect(screen.getByText('对话搜索索引')).toBeInTheDocument()
    expect(screen.getByText('对话快照缓存')).toBeInTheDocument()
    expect(screen.getByText('Git 分支引用缓存')).toBeInTheDocument()

    // Refresh re-queries both host and client caches
    await user.click(screen.getByRole('button', { name: '刷新' }))
    await waitFor(() => expect(getHost).toHaveBeenCalledTimes(2))
    expect(inspectClient).toHaveBeenCalledTimes(2)

    // Clear removes both host disk caches and browser IndexedDB caches and updates totals immediately
    await user.click(screen.getByRole('button', { name: '清理缓存' }))
    await waitFor(() => expect(clearHost).toHaveBeenCalledTimes(1))
    expect(clearClient).toHaveBeenCalledTimes(1)
    expect(await screen.findByText(/总计 0 B/)).toBeInTheDocument()
    expect(screen.getByRole('status')).toHaveTextContent('已清理全部可重建缓存。')
  })

  it('gracefully labels host-only caches in Remote Web mode while allowing browser cache clear', async () => {
    const user = userEvent.setup()
    const getHost = vi.spyOn(tauriApi.api, 'getCacheStorageSummary').mockResolvedValue(POPULATED_HOST_SUMMARY)
    const clearHost = vi.spyOn(tauriApi.api, 'clearAppCaches').mockResolvedValue(EMPTY_HOST_SUMMARY)
    vi.spyOn(clientCacheDb, 'inspectClientCaches')
      .mockResolvedValueOnce(POPULATED_CLIENT_SUMMARY)
      .mockResolvedValueOnce(EMPTY_CLIENT_SUMMARY)
    const clearClient = vi.spyOn(clientCacheDb, 'clearAllClientCaches').mockResolvedValue(undefined)

    render(<CacheStorageSection lang="en" hostCachesAvailable={false} />)

    expect(await screen.findByText(/Local browser cache total 2\.0 KB/)).toBeInTheDocument()
    expect(screen.getByText('Desktop only')).toBeInTheDocument()
    expect(getHost).not.toHaveBeenCalled()

    await user.click(screen.getByRole('button', { name: 'Clear cache' }))
    await waitFor(() => expect(clearClient).toHaveBeenCalledTimes(1))
    expect(clearHost).not.toHaveBeenCalled()
    expect(await screen.findByText(/Local browser cache total 0 B/)).toBeInTheDocument()
    expect(screen.getByRole('status')).toHaveTextContent('Rebuildable caches cleared.')
  })

  it('reports clear and user-triggered refresh failures via notifyError', async () => {
    const user = userEvent.setup()
    const notifySpy = vi.spyOn(appNoticeStore, 'notifyError').mockImplementation(() => {})
    vi.spyOn(tauriApi.api, 'getCacheStorageSummary')
      .mockResolvedValueOnce(POPULATED_HOST_SUMMARY)
      .mockRejectedValueOnce(new Error('disk offline'))
    vi.spyOn(tauriApi.api, 'clearAppCaches').mockRejectedValueOnce(new Error('permission denied'))
    vi.spyOn(clientCacheDb, 'inspectClientCaches').mockResolvedValue(POPULATED_CLIENT_SUMMARY)
    vi.spyOn(clientCacheDb, 'clearAllClientCaches').mockResolvedValue(undefined)

    render(<CacheStorageSection lang="en" hostCachesAvailable={true} />)
    await screen.findByText(/Total 5\.0 KB/)

    await user.click(screen.getByRole('button', { name: 'Refresh' }))
    await waitFor(() => expect(notifySpy).toHaveBeenCalledWith(expect.stringContaining('disk offline')))

    await user.click(screen.getByRole('button', { name: 'Clear cache' }))
    await waitFor(() => expect(notifySpy).toHaveBeenCalledWith(expect.stringContaining('permission denied')))
  })

  it('does not re-inspect on language toggle and never leaves buttons stuck disabled when props change mid-clear', async () => {
    const user = userEvent.setup()
    let resolveClear!: (summary: CacheStorageSummary) => void
    const clearPromise = new Promise<CacheStorageSummary>((resolve) => {
      resolveClear = resolve
    })
    const getHost = vi.spyOn(tauriApi.api, 'getCacheStorageSummary').mockResolvedValue(POPULATED_HOST_SUMMARY)
    vi.spyOn(tauriApi.api, 'clearAppCaches').mockReturnValue(clearPromise)
    vi.spyOn(clientCacheDb, 'inspectClientCaches').mockResolvedValue(POPULATED_CLIENT_SUMMARY)
    vi.spyOn(clientCacheDb, 'clearAllClientCaches').mockResolvedValue(undefined)

    const { rerender } = render(<CacheStorageSection lang="zh" hostCachesAvailable={true} />)
    await screen.findByText(/总计 5\.0 KB/)
    expect(getHost).toHaveBeenCalledTimes(1)

    // Language toggle should NOT re-trigger disk inspection
    rerender(<CacheStorageSection lang="en" hostCachesAvailable={true} />)
    expect(getHost).toHaveBeenCalledTimes(1)

    // Start clearing, then toggle hostCachesAvailable mid-flight (bumping requestIdRef via re-inspect)
    await user.click(screen.getByRole('button', { name: 'Clear cache' }))
    expect(screen.getByRole('button', { name: 'Clearing…' })).toBeDisabled()
    rerender(<CacheStorageSection lang="en" hostCachesAvailable={false} />)

    resolveClear(EMPTY_HOST_SUMMARY)
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Clear cache' })).toBeEnabled()
      expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled()
    })
  })
})
