import { useCallback, useEffect, useRef, useState } from 'react'
import { RefreshCw, Trash2 } from 'lucide-react'
import { SettingsGroup, SettingRow } from './components'
import { Button } from '../components/Button'
import { notifyError } from '../components/appNoticeStore'
import type { Lang } from '../components/i18n'
import { isRemoteWebSession } from '../api/remoteBridge'
import { api, isTauriRuntime, type CacheStorageSummary } from '../api/tauri'
import {
  clearAllClientCaches,
  inspectClientCaches,
  type ClientCacheInspectionSummary,
  type ClientCacheStoreName,
} from '../utils/clientCacheDb'

function formatCacheBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB']
  let value = bytes
  let idx = 0
  while (value >= 1024 && idx < units.length - 1) {
    value /= 1024
    idx += 1
  }
  if (idx === 0) return `${Math.round(value)} B`
  return `${value >= 100 ? value.toFixed(0) : value.toFixed(1)} ${units[idx]}`
}

function hostCategoryLabel(id: string, zh: boolean): string {
  switch (id) {
    case 'external_cli':
      return zh ? '外部 CLI 探测缓存' : 'External CLI discovery'
    case 'pull_requests':
      return zh ? 'Pull Request 缓存' : 'Pull request cache'
    case 'workspace_board':
      return zh ? '工作区看板缓存' : 'Workspace board cache'
    case 'worktree_checkouts':
      return zh ? '工作树检出缓存' : 'Worktree checkouts cache'
    case 'shell_env':
      return zh ? 'Shell 环境快照' : 'Shell environment snapshot'
    case 'search_index':
      return zh ? '对话搜索索引' : 'Conversation search index'
    default:
      return id
  }
}

function clientStoreLabel(store: ClientCacheStoreName, zh: boolean): string {
  switch (store) {
    case 'shell':
      return zh ? '窗口与导航缓存' : 'Shell cache'
    case 'thread':
      return zh ? '对话快照缓存' : 'Thread snapshots'
    case 'server-config':
      return zh ? '宿主配置缓存' : 'Host config cache'
    case 'vcs-refs':
      return zh ? 'Git 分支引用缓存' : 'Git refs cache'
    case 'pull-request':
      return zh ? 'PR 列表缓存' : 'Pull request cache'
    case 'project-favicon':
      return zh ? '项目图标缓存' : 'Project icons'
    case 'composer-draft':
      return zh ? '输入框草稿缓存' : 'Composer drafts'
  }
}

function formatErrorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

export function CacheStorageSection({
  lang,
  hostCachesAvailable = isTauriRuntime() && !isRemoteWebSession(),
}: {
  lang: Lang
  hostCachesAvailable?: boolean
}) {
  const zh = lang === 'zh'
  const zhRef = useRef(zh)
  zhRef.current = zh
  const [hostSummary, setHostSummary] = useState<CacheStorageSummary | null>(null)
  const [clientSummary, setClientSummary] = useState<ClientCacheInspectionSummary | null>(null)
  const [loading, setLoading] = useState(false)
  const [clearing, setClearing] = useState(false)
  const [statusMessage, setStatusMessage] = useState<string | null>(null)
  const requestIdRef = useRef(0)
  const inspectIdRef = useRef(0)
  const clearingRef = useRef(false)
  const mountedRef = useRef(true)

  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
    }
  }, [])

  const inspect = useCallback(
    async (userInitiated: boolean) => {
      const reqId = ++requestIdRef.current
      const inspectId = ++inspectIdRef.current
      setLoading(true)
      if (userInitiated) setStatusMessage(null)
      try {
        const [nextHost, nextClient] = await Promise.all([
          hostCachesAvailable ? api.getCacheStorageSummary() : Promise.resolve(null),
          inspectClientCaches(),
        ])
        if (!mountedRef.current || requestIdRef.current !== reqId) return
        setHostSummary(nextHost)
        setClientSummary(nextClient)
      } catch (error) {
        if (!mountedRef.current || requestIdRef.current !== reqId) return
        if (userInitiated) {
          const isZh = zhRef.current
          notifyError(`${isZh ? '读取缓存大小失败' : 'Failed to inspect caches'}: ${formatErrorMessage(error)}`)
        }
      } finally {
        if (mountedRef.current && inspectIdRef.current === inspectId) {
          setLoading(false)
        }
      }
    },
    [hostCachesAvailable],
  )

  useEffect(() => {
    void inspect(false)
  }, [inspect])

  const handleClear = useCallback(async () => {
    if (clearingRef.current) return
    clearingRef.current = true
    const reqId = ++requestIdRef.current
    setClearing(true)
    setStatusMessage(null)
    try {
      const [nextHost] = await Promise.all([
        hostCachesAvailable ? api.clearAppCaches() : Promise.resolve(null),
        clearAllClientCaches(),
      ])
      const nextClient = await inspectClientCaches()
      if (!mountedRef.current || requestIdRef.current !== reqId) return
      setHostSummary(nextHost)
      setClientSummary(nextClient)
      setStatusMessage(zhRef.current ? '已清理全部可重建缓存。' : 'Rebuildable caches cleared.')
    } catch (error) {
      if (!mountedRef.current || requestIdRef.current !== reqId) return
      notifyError(`${zhRef.current ? '清理缓存失败' : 'Failed to clear caches'}: ${formatErrorMessage(error)}`)
    } finally {
      clearingRef.current = false
      if (mountedRef.current) {
        setClearing(false)
      }
    }
  }, [hostCachesAvailable])

  const hostBytes = hostCachesAvailable ? (hostSummary?.totalBytes ?? 0) : 0
  const clientBytes = clientSummary?.totalBytes ?? 0
  const totalBytes = hostBytes + clientBytes
  const clientEntries = clientSummary?.stores.reduce((sum, item) => sum + item.count, 0) ?? 0
  const nonEmptyClientStores = clientSummary?.stores.filter((item) => item.count > 0 || item.bytes > 0) ?? []

  const summaryDesc = loading && !clientSummary && (!hostCachesAvailable || !hostSummary)
    ? (zh ? '正在统计缓存占用…' : 'Calculating cache usage…')
    : hostCachesAvailable
      ? (zh
        ? `总计 ${formatCacheBytes(totalBytes)}（宿主机 ${hostSummary?.totalFiles ?? 0} 个文件 · 浏览器 ${clientEntries} 条记录）`
        : `Total ${formatCacheBytes(totalBytes)} (${hostSummary?.totalFiles ?? 0} host files · ${clientEntries} browser entries)`)
      : (zh
        ? `当前浏览器缓存总计 ${formatCacheBytes(totalBytes)}（${clientEntries} 条记录）`
        : `Local browser cache total ${formatCacheBytes(totalBytes)} (${clientEntries} entries)`)

  return (
    <SettingsGroup
      title={zh ? '缓存与存储' : 'Cache & storage'}
      description={
        zh
          ? '以下均为可自动重建的派生缓存，清理不会影响对话历史、设置、用量统计或任何凭据。'
          : 'All items below are derived, rebuildable caches. Clearing them never affects conversations, settings, usage history, or credentials.'
      }
    >
      <SettingRow
        label={zh ? '可重建缓存占用' : 'Rebuildable cache usage'}
        description={summaryDesc}
      >
        <div className="flex items-center gap-2">
          <Button
            size="sm"
            variant="ghost"
            onClick={() => void inspect(true)}
            disabled={loading || clearing}
            data-tauri-drag-region="false"
          >
            <RefreshCw size={11} className={loading ? 'animate-spin' : ''} />
            {zh ? '刷新' : 'Refresh'}
          </Button>
          <Button
            size="sm"
            onClick={() => void handleClear()}
            disabled={loading || clearing}
            data-tauri-drag-region="false"
          >
            <Trash2 size={11} />
            {clearing ? (zh ? '正在清理…' : 'Clearing…') : (zh ? '清理缓存' : 'Clear cache')}
          </Button>
        </div>
      </SettingRow>

      {hostCachesAvailable ? (
        <SettingRow
          stack
          label={
            <div className="flex items-center justify-between gap-3">
              <span>{zh ? '宿主机磁盘缓存' : 'Host disk cache'}</span>
              <span className="kv-tag tabular-nums">{formatCacheBytes(hostBytes)}</span>
            </div>
          }
          description={
            zh
              ? '位于应用缓存目录与派生搜索索引目录，仅包含外部 CLI 探测、PR、看板、工作树、Shell 环境和搜索索引。'
              : 'Stored in the app cache directory and derived search index; includes CLI discovery, PRs, board, worktrees, shell env, and search index.'
          }
        >
          {hostSummary && (
            <div className="mt-2 grid grid-cols-1 gap-1.5 sm:grid-cols-2">
              {hostSummary.categories.map((cat) => (
                <div
                  key={cat.id}
                  className="flex items-center justify-between gap-2 rounded-lg border border-[var(--divider)] px-2.5 py-1.5 text-[12px]"
                >
                  <span className="truncate text-[var(--text-muted)]">{hostCategoryLabel(cat.id, zh)}</span>
                  <span className="shrink-0 font-mono text-[11px] text-[var(--text)] tabular-nums">
                    {formatCacheBytes(cat.bytes)}
                    {cat.fileCount > 0 ? ` · ${cat.fileCount}` : ''}
                  </span>
                </div>
              ))}
            </div>
          )}
        </SettingRow>
      ) : (
        <SettingRow
          label={zh ? '宿主机磁盘缓存' : 'Host disk cache'}
          description={
            zh
              ? '宿主机磁盘缓存仅支持在本地桌面端管理；远程网页会话可随时清理当前浏览器缓存。'
              : 'Host disk caches are managed from the local desktop app; you can still clear this browser’s cache here.'
          }
        >
          <span className="kv-tag">{zh ? '仅本地桌面端' : 'Desktop only'}</span>
        </SettingRow>
      )}

      <SettingRow
        stack
        label={
          <div className="flex items-center justify-between gap-3">
            <span>{zh ? '浏览器本地缓存 (IndexedDB)' : 'Local browser cache (IndexedDB)'}</span>
            <span className="kv-tag tabular-nums">{formatCacheBytes(clientBytes)}</span>
          </div>
        }
        description={
          nonEmptyClientStores.length === 0
            ? (zh ? '当前无已缓存条目。' : 'No cached entries.')
            : (zh
              ? `共 ${clientEntries} 条本地缓存记录，涵盖最近对话快照、Git 引用、PR 与草稿。`
              : `${clientEntries} cached entries across thread snapshots, Git refs, pull requests, and drafts.`)
        }
      >
        {nonEmptyClientStores.length > 0 && (
          <div className="mt-2 grid grid-cols-1 gap-1.5 sm:grid-cols-2">
            {nonEmptyClientStores.map((item) => (
              <div
                key={item.store}
                className="flex items-center justify-between gap-2 rounded-lg border border-[var(--divider)] px-2.5 py-1.5 text-[12px]"
              >
                <span className="truncate text-[var(--text-muted)]">{clientStoreLabel(item.store, zh)}</span>
                <span className="shrink-0 font-mono text-[11px] text-[var(--text)] tabular-nums">
                  {formatCacheBytes(item.bytes)} · {item.count}
                </span>
              </div>
            ))}
          </div>
        )}
      </SettingRow>

      {statusMessage && (
        <div className="kv-row">
          <p role="status" aria-live="polite" className="text-[12px] text-[var(--text-muted)]">
            {statusMessage}
          </p>
        </div>
      )}
    </SettingsGroup>
  )
}
