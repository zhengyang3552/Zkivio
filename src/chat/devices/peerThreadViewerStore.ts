import { useSyncExternalStore } from 'react'
import type { PeerRelayThreadMessage } from '../../api/peerHandoffContracts'
import {
  createBrowserEnvironmentCacheStorage,
  getSharedEnvironmentRegistry,
  type EnvironmentAuxiliaryCacheStorage,
} from '../../environment-runtime/public/index'

export interface PeerThreadViewerTarget {
  readonly environmentId: string
  readonly threadId: string
  readonly title?: string
}

export interface CachedPeerThreadSnapshot {
  readonly environmentId: string
  readonly threadId: string
  readonly title: string | null
  readonly messages: ReadonlyArray<PeerRelayThreadMessage>
  readonly hasMoreHistory: boolean
  readonly nextCursor: string | null
  readonly cachedAt: number
}

const MAX_CACHED_MESSAGES = 60
const MAX_MESSAGE_CONTENT_CHARS = 16_384

let defaultStorage: EnvironmentAuxiliaryCacheStorage | null = null
let activeStorage: EnvironmentAuxiliaryCacheStorage | null = null

function getActiveStorage(): EnvironmentAuxiliaryCacheStorage {
  if (activeStorage) return activeStorage
  if (!defaultStorage) {
    defaultStorage = createBrowserEnvironmentCacheStorage()
  }
  return defaultStorage
}

let currentViewerTarget: PeerThreadViewerTarget | null = null
let currentCachedSnapshot: CachedPeerThreadSnapshot | null = null
let openGeneration = 0

const snapshotMemory = new Map<string, CachedPeerThreadSnapshot>()
const threadGenerations = new Map<string, number>()
const viewerListeners = new Set<() => void>()

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function threadKey(environmentId: string, threadId: string): string {
  return `${environmentId}\0${threadId}`
}

function getThreadGeneration(key: string): number {
  return threadGenerations.get(key) ?? 0
}

function bumpThreadGeneration(key: string): number {
  const next = getThreadGeneration(key) + 1
  threadGenerations.set(key, next)
  return next
}

function isPeerRelayThreadMessage(value: unknown): value is PeerRelayThreadMessage {
  if (!isRecord(value)) return false
  if (typeof value.id !== 'string' || typeof value.role !== 'string' || typeof value.content !== 'string') {
    return false
  }
  if (value.createdAt !== undefined && typeof value.createdAt !== 'number' && typeof value.createdAt !== 'string') {
    return false
  }
  if (value.timestamp !== undefined && typeof value.timestamp !== 'number' && typeof value.timestamp !== 'string') {
    return false
  }
  if (value.status !== undefined && typeof value.status !== 'string') return false
  if (value.toolName !== undefined && typeof value.toolName !== 'string') return false
  if (value.toolCallId !== undefined && typeof value.toolCallId !== 'string') return false
  return true
}

export function isCachedPeerThreadSnapshot(value: unknown): value is CachedPeerThreadSnapshot {
  if (!isRecord(value)) return false
  if (typeof value.environmentId !== 'string' || !value.environmentId.trim()) return false
  if (typeof value.threadId !== 'string' || !value.threadId.trim()) return false
  if (value.title !== null && typeof value.title !== 'string') return false
  if (!Array.isArray(value.messages) || !value.messages.every(isPeerRelayThreadMessage)) return false
  if (typeof value.hasMoreHistory !== 'boolean') return false
  if (value.nextCursor !== null && typeof value.nextCursor !== 'string') return false
  if (typeof value.cachedAt !== 'number' || !Number.isFinite(value.cachedAt)) return false
  return true
}

function compactMessage(msg: PeerRelayThreadMessage): PeerRelayThreadMessage {
  const content =
    msg.content.length > MAX_MESSAGE_CONTENT_CHARS
      ? `${msg.content.slice(0, MAX_MESSAGE_CONTENT_CHARS)}…`
      : msg.content
  const createdAt = msg.createdAt ?? msg.timestamp
  return {
    id: msg.id,
    role: msg.role,
    content,
    ...(createdAt !== undefined ? { createdAt } : {}),
    ...(msg.status !== undefined ? { status: msg.status } : {}),
    ...(msg.toolName !== undefined ? { toolName: msg.toolName } : {}),
    ...(msg.toolCallId !== undefined ? { toolCallId: msg.toolCallId } : {}),
  }
}

function isConfirmedDeletedInShell(environmentId: string, threadId: string): boolean {
  try {
    return getSharedEnvironmentRegistry().getShellState(environmentId).removedAt.has(threadId)
  } catch {
    return false
  }
}

export function isPeerThreadDeletedError(error: unknown): boolean {
  if (isRecord(error) && (error.status === 404 || error.status === 410)) return true
  const message =
    typeof error === 'string'
      ? error
      : error instanceof Error
        ? error.message
        : isRecord(error) && typeof error.message === 'string'
          ? error.message
          : ''
  return /\b(404|410)\b|not[\s_-]?found|deleted|no such (thread|conversation)|does not exist|gone/i.test(
    message,
  )
}

function emitViewerChange(): void {
  for (const listener of viewerListeners) {
    listener()
  }
}

export function openPeerThreadViewer(target: PeerThreadViewerTarget): void {
  openGeneration += 1
  const expectedOpen = openGeneration
  currentViewerTarget = target
  const key = threadKey(target.environmentId, target.threadId)

  if (isConfirmedDeletedInShell(target.environmentId, target.threadId)) {
    currentCachedSnapshot = null
    void removePeerThreadSnapshot(target.environmentId, target.threadId)
    emitViewerChange()
    return
  }

  const syncHit = snapshotMemory.get(key) ?? null
  currentCachedSnapshot = syncHit
  emitViewerChange()

  if (syncHit) return

  const expectedThreadGen = getThreadGeneration(key)
  void getActiveStorage()
    .loadThread<CachedPeerThreadSnapshot>(
      target.environmentId,
      target.threadId,
      isCachedPeerThreadSnapshot,
    )
    .then((loaded) => {
      if (!loaded) return
      if (loaded.environmentId !== target.environmentId || loaded.threadId !== target.threadId) {
        void getActiveStorage().removeThread(target.environmentId, target.threadId).catch(() => {})
        return
      }
      // Never let a delayed IndexedDB read overwrite newer live data or resurrect a deleted thread.
      if (expectedThreadGen !== getThreadGeneration(key)) return
      if (isConfirmedDeletedInShell(target.environmentId, target.threadId)) {
        void removePeerThreadSnapshot(target.environmentId, target.threadId)
        return
      }
      snapshotMemory.set(key, loaded)
      if (
        openGeneration === expectedOpen &&
        currentViewerTarget?.environmentId === target.environmentId &&
        currentViewerTarget?.threadId === target.threadId
      ) {
        currentCachedSnapshot = loaded
        emitViewerChange()
      }
    })
    .catch(() => {})
}

export function closePeerThreadViewer(): void {
  if (!currentViewerTarget) return
  openGeneration += 1
  currentViewerTarget = null
  currentCachedSnapshot = null
  emitViewerChange()
}

export async function savePeerThreadSnapshot(input: {
  readonly environmentId: string
  readonly threadId: string
  readonly title?: string | null
  readonly messages: ReadonlyArray<PeerRelayThreadMessage>
  readonly hasMoreHistory?: boolean
  readonly nextCursor?: string | null
}): Promise<boolean> {
  if (!input.environmentId || !input.threadId) return false
  const key = threadKey(input.environmentId, input.threadId)
  const existing = snapshotMemory.get(key)
  const compact: CachedPeerThreadSnapshot = {
    environmentId: input.environmentId,
    threadId: input.threadId,
    title: input.title !== undefined ? input.title : (existing?.title ?? null),
    messages: input.messages.slice(-MAX_CACHED_MESSAGES).map(compactMessage),
    hasMoreHistory: input.hasMoreHistory ?? existing?.hasMoreHistory ?? false,
    nextCursor: input.nextCursor !== undefined ? input.nextCursor : (existing?.nextCursor ?? null),
    cachedAt: Date.now(),
  }
  bumpThreadGeneration(key)
  snapshotMemory.set(key, compact)
  if (
    currentViewerTarget?.environmentId === input.environmentId &&
    currentViewerTarget?.threadId === input.threadId
  ) {
    currentCachedSnapshot = compact
    emitViewerChange()
  }
  try {
    return await getActiveStorage().saveThread(input.environmentId, input.threadId, compact)
  } catch {
    return false
  }
}

export async function removePeerThreadSnapshot(
  environmentId: string,
  threadId: string,
): Promise<void> {
  if (!environmentId || !threadId) return
  const key = threadKey(environmentId, threadId)
  bumpThreadGeneration(key)
  snapshotMemory.delete(key)
  if (
    currentViewerTarget?.environmentId === environmentId &&
    currentViewerTarget?.threadId === threadId &&
    currentCachedSnapshot !== null
  ) {
    currentCachedSnapshot = null
    emitViewerChange()
  }
  try {
    await getActiveStorage().removeThread(environmentId, threadId)
  } catch {
    // Unavailable storage must not break cleanup.
  }
}

export function getPeerThreadCachedSnapshot(): CachedPeerThreadSnapshot | null {
  return currentCachedSnapshot
}

export function usePeerThreadViewerTarget(): PeerThreadViewerTarget | null {
  return useSyncExternalStore(
    (listener) => {
      viewerListeners.add(listener)
      return () => {
        viewerListeners.delete(listener)
      }
    },
    () => currentViewerTarget,
    () => null,
  )
}

export function usePeerThreadCachedSnapshot(): CachedPeerThreadSnapshot | null {
  return useSyncExternalStore(
    (listener) => {
      viewerListeners.add(listener)
      return () => {
        viewerListeners.delete(listener)
      }
    },
    () => currentCachedSnapshot,
    () => null,
  )
}

/**
 * Parses `peer:<environmentId>:<remoteThreadId>` or `peer://<environmentId>/<remoteThreadId>`.
 */
export function parsePeerDelegatedThreadId(rawId: string): PeerThreadViewerTarget | null {
  const trimmed = rawId.trim()
  if (trimmed.startsWith('peer://')) {
    const rest = trimmed.slice('peer://'.length)
    const slashIdx = rest.indexOf('/')
    if (slashIdx <= 0 || slashIdx >= rest.length - 1) return null
    return {
      environmentId: decodeURIComponent(rest.slice(0, slashIdx)),
      threadId: decodeURIComponent(rest.slice(slashIdx + 1)),
    }
  }
  if (trimmed.startsWith('peer:')) {
    const rest = trimmed.slice('peer:'.length)
    const colonIdx = rest.indexOf(':')
    if (colonIdx <= 0 || colonIdx >= rest.length - 1) return null
    return {
      environmentId: rest.slice(0, colonIdx),
      threadId: rest.slice(colonIdx + 1),
    }
  }
  return null
}

/** Test-only helper to inject a mock auxiliary cache storage. */
export function setPeerThreadCacheStorageForTests(
  storage: EnvironmentAuxiliaryCacheStorage | null,
): void {
  activeStorage = storage
}

/** Test-only helper to reset viewer state and memory cache (optionally keeping IndexedDB). */
export function resetPeerThreadViewerStoreForTests({ keepStorage = false } = {}): void {
  openGeneration += 1
  const entries = [...snapshotMemory.values()]
  currentViewerTarget = null
  currentCachedSnapshot = null
  snapshotMemory.clear()
  threadGenerations.clear()
  if (!keepStorage) {
    for (const entry of entries) {
      void getActiveStorage().removeThread(entry.environmentId, entry.threadId).catch(() => {})
    }
  }
  emitViewerChange()
}
