// 拉取请求列表与详情缓存：键为「设备 + 工作目录 + 状态/编号」。
// 渲染读取始终走同步内存 Map，持久化异步落盘到统一有界 IndexedDB（`pull-request` 表），
// 并在首次读取时一次性迁移并清理旧版 localStorage 键，释放 localStorage 配额。
import { environmentView } from '../../api/environmentView'
import { dockApi } from './api'
import { isTauriRuntime } from '../utils'
import type {
  PullRequestDetail,
  PullRequestItem,
  PullRequestList,
  PullRequestStateFilter,
} from '../../api/dockContracts'
import {
  clearClientCacheStore,
  isClientCacheIndexedDbAvailable,
  listClientCache,
  listClientCacheFallbackSync,
  writeClientCache,
} from '../../utils/clientCacheDb'

export type CachedList = { data: PullRequestList; at: number }
export type CachedDetail = { data: PullRequestDetail; at: number }

const LEGACY_STORAGE_KEY = 'kivio-dock-pr-cache-v2'
const PR_CACHE_SCHEMA_VERSION = 1
const LIST_STORAGE_PREFIX = 'list:'
const DETAIL_STORAGE_PREFIX = 'detail:'
const SIDEBAR_WARM_STALE_MS = 5 * 60_000
export const PR_STATES: PullRequestStateFilter[] = ['open', 'merged', 'closed', 'all']

type PersistedPullRequestEntry =
  | { readonly kind: 'list'; readonly key: string; readonly data: PullRequestList; readonly at: number }
  | { readonly kind: 'detail'; readonly key: string; readonly data: PullRequestDetail; readonly at: number }

let memory: Map<string, CachedList> | null = null
let detailMemory: Map<string, CachedDetail> | null = null
const freshDetailMemory = new Map<string, PullRequestDetail>()
let hydrationPromise: Promise<void> | null = null
let resetGeneration = 0
const modifiedListKeys = new Set<string>()
const modifiedDetailKeys = new Set<string>()

const inflight = new Map<string, Promise<PullRequestList>>()
const warmAttemptedAt = new Map<string, number>()
const listeners = new Set<() => void>()
let cacheVersion = 0

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function isPersistedPullRequestEntry(value: unknown): value is PersistedPullRequestEntry {
  if (!isRecord(value)) return false
  if (typeof value.key !== 'string' || typeof value.at !== 'number' || !Number.isFinite(value.at)) {
    return false
  }
  if (value.kind === 'list') {
    return isRecord(value.data) && Array.isArray(value.data.items) && typeof value.data.status === 'string'
  }
  if (value.kind === 'detail') {
    return (
      isRecord(value.data) &&
      typeof value.data.number === 'number' &&
      Array.isArray(value.data.checks) &&
      Array.isArray(value.data.reviews) &&
      Array.isArray(value.data.files)
    )
  }
  return false
}

function extractEnvironmentId(key: string): string {
  if (key.startsWith('[')) {
    try {
      const parsed: unknown = JSON.parse(key)
      if (Array.isArray(parsed) && typeof parsed[0] === 'string') return parsed[0]
    } catch {
      // Fall through to empty environment scope.
    }
  }
  return ''
}

function notifyCacheListeners() {
  cacheVersion += 1
  for (const listener of listeners) listener()
}

export function subscribePullRequestCache(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export function getPullRequestCacheVersion(): number {
  return cacheVersion
}

export function cacheKey(workdir: string, state: PullRequestStateFilter) {
  return JSON.stringify([environmentView().environmentId, workdir, state])
}

export function detailCacheKey(workdir: string, number: number, fingerprint = '') {
  return JSON.stringify([environmentView().environmentId, workdir, number, fingerprint])
}

function migrateLegacyLocalStorage(target: Map<string, CachedList>): Promise<void>[] {
  const migrations: Promise<void>[] = []
  try {
    if (typeof window === 'undefined' || !window.localStorage) return migrations
    const rawText = window.localStorage.getItem(LEGACY_STORAGE_KEY)
    if (rawText === null) return migrations
    // Reclaim localStorage quota immediately even if the legacy payload is malformed.
    window.localStorage.removeItem(LEGACY_STORAGE_KEY)
    const raw: unknown = JSON.parse(rawText)
    if (!Array.isArray(raw)) return migrations
    for (const entry of raw) {
      if (!Array.isArray(entry) || typeof entry[0] !== 'string' || !isRecord(entry[1])) continue
      const candidate = entry[1]
      if (!isRecord(candidate.data) || !Array.isArray(candidate.data.items)) continue
      const at = typeof candidate.at === 'number' && Number.isFinite(candidate.at) ? candidate.at : Date.now()
      const list = candidate.data as unknown as PullRequestList
      target.set(entry[0], { data: list, at })
      if (list.status === 'ready') {
        const persisted: PersistedPullRequestEntry = { kind: 'list', key: entry[0], data: list, at }
        migrations.push(
          writeClientCache('pull-request', `${LIST_STORAGE_PREFIX}${entry[0]}`, persisted, {
            schemaVersion: PR_CACHE_SCHEMA_VERSION,
            environmentId: extractEnvironmentId(entry[0]),
            updatedAt: at,
          }).then(() => {}, () => {}),
        )
      }
    }
  } catch {
    // 损坏或不可用的存储只影响首屏速度，不影响读取。
  }
  return migrations
}

function applyPersistedEntries(
  rows: ReadonlyArray<{ key: string; entry: { payload: PersistedPullRequestEntry } }>,
  listMap: Map<string, CachedList>,
  detailMap: Map<string, CachedDetail>,
): boolean {
  let changed = false
  for (const { entry } of rows) {
    const item = entry.payload
    if (item.kind === 'list') {
      if (modifiedListKeys.has(item.key)) continue
      const existing = listMap.get(item.key)
      if (!existing || item.at > existing.at) {
        listMap.set(item.key, { data: item.data, at: item.at })
        changed = true
      }
    } else if (item.kind === 'detail') {
      if (modifiedDetailKeys.has(item.key)) continue
      const existing = detailMap.get(item.key)
      if (!existing || item.at > existing.at) {
        detailMap.set(item.key, { data: item.data, at: item.at })
        changed = true
      }
    }
  }
  return changed
}

function ensureStores(): { lists: Map<string, CachedList>; details: Map<string, CachedDetail> } {
  if (memory && detailMemory) return { lists: memory, details: detailMemory }
  const lists = new Map<string, CachedList>()
  const details = new Map<string, CachedDetail>()
  memory = lists
  detailMemory = details

  const migrations = migrateLegacyLocalStorage(lists)

  if (!isClientCacheIndexedDbAvailable()) {
    const fallbackRows = listClientCacheFallbackSync<PersistedPullRequestEntry>('pull-request', {
      schemaVersion: PR_CACHE_SCHEMA_VERSION,
      validate: isPersistedPullRequestEntry,
    })
    applyPersistedEntries(fallbackRows, lists, details)
    return { lists, details }
  }

  const generation = resetGeneration
  hydrationPromise = (async () => {
    if (migrations.length > 0) await Promise.all(migrations)
    const rows = await listClientCache<PersistedPullRequestEntry>('pull-request', {
      schemaVersion: PR_CACHE_SCHEMA_VERSION,
      validate: isPersistedPullRequestEntry,
    })
    if (generation !== resetGeneration || memory !== lists || detailMemory !== details) return
    if (applyPersistedEntries(rows, lists, details)) {
      notifyCacheListeners()
    }
  })().catch(() => {
    // Unavailable IndexedDB degrades cleanly to in-memory caching.
  })

  return { lists, details }
}

function store(): Map<string, CachedList> {
  return ensureStores().lists
}

function detailStore(): Map<string, CachedDetail> {
  return ensureStores().details
}

/** Triggers and awaits IndexedDB hydration (and any one-time legacy localStorage migration). */
export async function hydratePullRequestCache(): Promise<void> {
  ensureStores()
  if (hydrationPromise) await hydrationPromise
}

export function readCache(key: string): CachedList | undefined {
  return store().get(key)
}

export function writeCache(key: string, data: PullRequestList, at = Date.now()) {
  store().set(key, { data, at })
  modifiedListKeys.add(key)
  if (data.status === 'ready') {
    const payload: PersistedPullRequestEntry = { kind: 'list', key, data, at }
    void writeClientCache('pull-request', `${LIST_STORAGE_PREFIX}${key}`, payload, {
      schemaVersion: PR_CACHE_SCHEMA_VERSION,
      environmentId: extractEnvironmentId(key),
      updatedAt: at,
    })
  }
  notifyCacheListeners()
}

export function readDetailCache(key: string): CachedDetail | undefined {
  return detailStore().get(key)
}

export function readFreshDetailCache(key: string): PullRequestDetail | undefined {
  return freshDetailMemory.get(key)
}

export function writeFreshDetailCache(key: string, data: PullRequestDetail) {
  freshDetailMemory.set(key, data)
}

export function writeDetailCache(key: string, data: PullRequestDetail, at = Date.now()) {
  detailStore().set(key, { data, at })
  modifiedDetailKeys.add(key)
  const payload: PersistedPullRequestEntry = { kind: 'detail', key, data, at }
  void writeClientCache('pull-request', `${DETAIL_STORAGE_PREFIX}${key}`, payload, {
    schemaVersion: PR_CACHE_SCHEMA_VERSION,
    environmentId: extractEnvironmentId(key),
    updatedAt: at,
  })
  notifyCacheListeners()
}

/** 侧栏后台低频预热 PR 缓存：仅在 Tauri 运行时、无新鲜缓存且未在冷却期时触发，不阻塞渲染。 */
export function warmPullRequests(workdir: string) {
  if (!workdir || !isTauriRuntime()) return
  const now = Date.now()
  const key = cacheKey(workdir, 'open')
  const lastAttempt = warmAttemptedAt.get(key) ?? 0
  if (now - lastAttempt < SIDEBAR_WARM_STALE_MS) return
  const cached = readCache(key)
  if (cached && now - cached.at < SIDEBAR_WARM_STALE_MS) return
  warmAttemptedAt.set(key, now)
  void fetchFirstPage(workdir, 'open').catch(() => {})
}

/** 从已缓存的 PR 列表中按分支名查找对应 PR（优先 open/draft，其次 merged/closed）。 */
export function findCachedPullRequestForBranch(
  workdirs: readonly (string | null | undefined)[],
  branch: string | null | undefined,
): PullRequestItem | null {
  const target = branch?.trim()
  if (!target) return null
  const uniqueDirs = [...new Set(workdirs.filter((dir): dir is string => Boolean(dir?.trim())))]
  if (uniqueDirs.length === 0) return null
  for (const state of PR_STATES) {
    for (const dir of uniqueDirs) {
      const data = readCache(cacheKey(dir, state))?.data
      if (!data || data.status !== 'ready') continue
      if (data.current?.headRef === target) return data.current
      const hit = data.items.find((item) => item.headRef === target)
      if (hit) return hit
    }
  }
  return null
}

/** 请求第一页；同一键已有请求在途时复用它，结果写入缓存。 */
export function fetchFirstPage(workdir: string, state: PullRequestStateFilter): Promise<PullRequestList> {
  const key = cacheKey(workdir, state)
  const pending = inflight.get(key)
  if (pending) return pending
  const request = dockApi
    .pullRequests(workdir, state)
    .then((data) => {
      writeCache(key, data)
      return data
    })
    .finally(() => inflight.delete(key))
  inflight.set(key, request)
  return request
}

export function isFetching(workdir: string, state: PullRequestStateFilter) {
  return inflight.has(cacheKey(workdir, state))
}

function matchesState(item: PullRequestItem, state: PullRequestStateFilter) {
  if (state === 'all') return true
  if (state === 'open') return item.state === 'open' || item.state === 'draft'
  return item.state === state
}

/**
 * 该状态还没有缓存时，用同一目录其他状态的缓存拼出占位列表（只用于等待期间展示）。
 * 没有任何可用缓存时返回 null。
 */
export function placeholderList(workdir: string, state: PullRequestStateFilter): PullRequestList | null {
  const sources = PR_STATES.map((other) => readCache(cacheKey(workdir, other))?.data).filter(
    (data): data is PullRequestList => Boolean(data && data.status === 'ready'),
  )
  if (!sources.length) return null
  const seen = new Set<number>()
  const items: PullRequestItem[] = []
  for (const source of sources) {
    for (const item of source.items) {
      if (seen.has(item.number) || !matchesState(item, state)) continue
      seen.add(item.number)
      items.push(item)
    }
  }
  items.sort((a, b) => (Date.parse(b.updatedAt) || 0) - (Date.parse(a.updatedAt) || 0))
  return { ...sources[0], items, totalCount: items.length, endCursor: null, hasMore: false }
}

/** 测试用：清空内存缓存；不保留存储时一并清除持久化内容（保留存储可模拟重启）。 */
export function resetPullRequestCache({ keepStorage = false } = {}) {
  resetGeneration += 1
  memory = null
  detailMemory = null
  freshDetailMemory.clear()
  hydrationPromise = null
  modifiedListKeys.clear()
  modifiedDetailKeys.clear()
  inflight.clear()
  warmAttemptedAt.clear()
  if (!keepStorage) {
    void clearClientCacheStore('pull-request')
    try {
      window.localStorage?.removeItem(LEGACY_STORAGE_KEY)
    } catch {
      // ignore
    }
  }
  notifyCacheListeners()
}
