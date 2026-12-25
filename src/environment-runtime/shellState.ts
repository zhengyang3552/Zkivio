import type { ExecutionEnvironmentDescriptor } from '../api/environmentContracts'
import {
  clearEnvironmentCache,
  clearVcsRefs,
  deleteClientCache,
  loadServerConfigCache,
  loadThreadSnapshotCache,
  loadVcsRefsCache,
  readClientCache,
  removeServerConfigCache,
  removeThreadSnapshotCache,
  removeVcsRefsCache,
  saveServerConfigCache,
  saveThreadSnapshotCache,
  saveVcsRefsCache,
  writeClientCache,
} from '../utils/clientCacheDb'
import { observeServerTime } from './clock'
import { ConnectionTransientError, type EnvironmentId } from './model'
import { waitUntilScrollIdle } from './scrollIdle'
import type { EnvironmentRpcSession } from './session'
import {
  applyShellStreamEventsWithStatus,
  mergeShellSnapshotProjects,
  normalizeShellResolvedChangeRow,
  normalizeShellSnapshot,
  normalizeShellStoredEvent,
  normalizeShellThreadRow,
  reuseUnchangedThreadShells,
  type ShellDirtyAggregateChange,
  type ShellSnapshot,
  type ShellStreamDeltaEvent,
  type ShellStreamItem,
} from './shellReducer'
import type { EnvironmentSupervisor } from './supervisor'

export const CACHE_RESUME_MAX_AGE_MS = 12 * 60 * 60 * 1000
export const SHELL_SYNC_WATCHDOG_TIMEOUT_MS = 5_000
const SHELL_READ_TIMEOUT_MS = 10_000
const SHELL_RETRY_DELAY_MS = 1_000

export type EnvironmentShellStatus = 'empty' | 'cached' | 'synchronizing' | 'live'

export interface ShellCacheOrigin {
  readonly serverVersion: string
  readonly databaseMigration: string | number | null
  readonly omitIdleSubagents: boolean
  readonly omitOlderSettled: boolean
  readonly snapshotAt: number
}

export type ShellOriginIdentity = Omit<ShellCacheOrigin, 'snapshotAt'>

export interface ShellCommandHistory {
  readonly rewind?: {
    readonly generation: number
    readonly session: EnvironmentRpcSession | undefined
    readonly bootstrap: boolean
  }
  readonly synchronizedSession?: EnvironmentRpcSession
}

export interface ShellCommandDispatch {
  readonly session: EnvironmentRpcSession
  readonly history: ShellCommandHistory | undefined
}

export function shellCommandHistoryInvalidated(
  dispatched: ShellCommandDispatch | undefined,
  current: ShellCommandHistory | undefined,
): boolean {
  if (dispatched === undefined || current === undefined) return false
  const { session, history } = dispatched
  const rewind = current.rewind
  return (
    (rewind !== undefined &&
      rewind !== history?.rewind &&
      (!rewind.bootstrap || (rewind.session !== undefined && rewind.session !== session))) ||
    (current.synchronizedSession !== undefined &&
      current.synchronizedSession !== history?.synchronizedSession &&
      current.synchronizedSession !== session)
  )
}

export interface EnvironmentShellState {
  readonly snapshot: ShellSnapshot | null
  readonly status: EnvironmentShellStatus
  readonly error: string | null
  readonly generation: number
  readonly commandHistory?: ShellCommandHistory
  readonly removedAt: ReadonlyMap<string, number>
}

export const EMPTY_REMOVED_AT: ReadonlyMap<string, number> = new Map()

export const EMPTY_SHELL_STATE: EnvironmentShellState = Object.freeze({
  snapshot: null,
  status: 'empty',
  error: null,
  generation: 0,
  removedAt: EMPTY_REMOVED_AT,
})

export function deriveShellIdentity(
  descriptor: Pick<
    ExecutionEnvironmentDescriptor,
    'serverVersion' | 'dbMigration' | 'databaseMigration' | 'capabilities'
  > | undefined,
): ShellOriginIdentity | null {
  if (!descriptor) return null
  const omitIdleSubagents = descriptor.capabilities?.shellThreadFamilies !== false
  const omitOlderSettled =
    descriptor.capabilities?.shellOlderSettled !== false && omitIdleSubagents
  return {
    serverVersion: descriptor.serverVersion,
    databaseMigration: descriptor.dbMigration ?? descriptor.databaseMigration ?? null,
    omitIdleSubagents,
    omitOlderSettled,
  }
}

export function sameShellIdentity(left: ShellOriginIdentity, right: ShellOriginIdentity): boolean {
  return (
    left.serverVersion === right.serverVersion &&
    left.databaseMigration === right.databaseMigration &&
    left.omitIdleSubagents === right.omitIdleSubagents &&
    left.omitOlderSettled === right.omitOlderSettled
  )
}

export function canResumeShellFromCache(
  origin: ShellCacheOrigin | undefined,
  identity: ShellOriginIdentity | null,
  nowMs: number,
): boolean {
  if (!origin || !identity) return false
  const age = nowMs - origin.snapshotAt
  return sameShellIdentity(origin, identity) && age >= 0 && age < CACHE_RESUME_MAX_AGE_MS
}

export interface ShellCacheStorage {
  remove?(environmentId: EnvironmentId): void
  load(environmentId: EnvironmentId): Promise<{
    snapshot: ShellSnapshot
    origin?: ShellCacheOrigin
  } | null>
  save(
    environmentId: EnvironmentId,
    snapshot: ShellSnapshot,
    origin?: ShellCacheOrigin,
    signal?: AbortSignal,
  ): Promise<void>
}

const SHELL_CACHE_SCHEMA_VERSION = 1
const DEFAULT_SHELL_CACHE_PREFIX = 'kivio:shell-cache:'

interface StoredShellPayload {
  readonly environmentId: EnvironmentId
  readonly snapshot: ShellSnapshot
  readonly origin?: ShellCacheOrigin
}

function isValidShellCacheOrigin(value: unknown): value is ShellCacheOrigin {
  if (!isRecord(value)) return false
  return (
    typeof value.serverVersion === 'string' &&
    (value.databaseMigration === null ||
      typeof value.databaseMigration === 'string' ||
      typeof value.databaseMigration === 'number') &&
    typeof value.omitIdleSubagents === 'boolean' &&
    typeof value.omitOlderSettled === 'boolean' &&
    typeof value.snapshotAt === 'number' &&
    Number.isFinite(value.snapshotAt)
  )
}

function isValidStoredShellPayload(value: unknown): value is StoredShellPayload {
  if (!isRecord(value)) return false
  if (typeof value.environmentId !== 'string' || !isRecord(value.snapshot)) return false
  if (
    typeof value.snapshot.snapshotSequence !== 'number' ||
    !Number.isFinite(value.snapshot.snapshotSequence)
  ) {
    return false
  }
  if (value.origin !== undefined && !isValidShellCacheOrigin(value.origin)) return false
  return true
}

function removeLegacyLocalShellCache(legacyKey: string): void {
  try {
    if (typeof localStorage !== 'undefined') localStorage.removeItem(legacyKey)
  } catch {
    // Blocked browser storage must not stop credential revocation or migration.
  }
}

function readAndClearLegacyLocalShellCache(
  legacyKey: string,
  environmentId: EnvironmentId,
): StoredShellPayload | null {
  let raw: string | null = null
  try {
    if (typeof localStorage === 'undefined') return null
    raw = localStorage.getItem(legacyKey)
    if (raw === null) return null
    // Reclaim localStorage quota immediately whether the legacy value is valid or corrupt.
    localStorage.removeItem(legacyKey)
  } catch {
    return null
  }
  try {
    const parsed: unknown = JSON.parse(raw)
    if (!isRecord(parsed) || parsed.environmentId !== environmentId || !isRecord(parsed.snapshot)) {
      return null
    }
    const candidate: StoredShellPayload = {
      environmentId,
      snapshot: parsed.snapshot as unknown as ShellSnapshot,
      ...(isValidShellCacheOrigin(parsed.origin) ? { origin: parsed.origin } : {}),
    }
    return isValidStoredShellPayload(candidate) ? candidate : null
  } catch {
    return null
  }
}

export function createBrowserShellCacheStorage(prefix = DEFAULT_SHELL_CACHE_PREFIX): ShellCacheStorage {
  return {
    remove(environmentId) {
      const storageKey = `${prefix}${environmentId}`
      void deleteClientCache('shell', storageKey)
      if (prefix === DEFAULT_SHELL_CACHE_PREFIX) {
        void clearEnvironmentCache(environmentId)
      }
      removeLegacyLocalShellCache(storageKey)
    },
    async load(environmentId) {
      const storageKey = `${prefix}${environmentId}`
      try {
        const hit = await readClientCache<StoredShellPayload>('shell', storageKey, {
          schemaVersion: SHELL_CACHE_SCHEMA_VERSION,
          validate: isValidStoredShellPayload,
        })
        if (hit && hit.payload.environmentId === environmentId) {
          return { snapshot: hit.payload.snapshot, origin: hit.payload.origin }
        }
        const migrated = readAndClearLegacyLocalShellCache(storageKey, environmentId)
        if (!migrated) return null
        await writeClientCache('shell', storageKey, migrated, {
          schemaVersion: SHELL_CACHE_SCHEMA_VERSION,
          environmentId,
        })
        return { snapshot: migrated.snapshot, origin: migrated.origin }
      } catch {
        return null
      }
    },
    async save(environmentId, snapshot, origin, signal) {
      await waitUntilScrollIdle(signal)
      if (signal?.aborted) return
      const validOrigin = origin && isValidShellCacheOrigin(origin) ? origin : undefined
      const payload: StoredShellPayload = {
        environmentId,
        snapshot,
        ...(validOrigin ? { origin: validOrigin } : {}),
      }
      await waitUntilScrollIdle(signal)
      if (signal?.aborted) return
      const storageKey = `${prefix}${environmentId}`
      try {
        await writeClientCache('shell', storageKey, payload, {
          schemaVersion: SHELL_CACHE_SCHEMA_VERSION,
          environmentId,
        })
      } catch {
        // Ignore unavailable storage; live shell state stays authoritative.
      }
      removeLegacyLocalShellCache(storageKey)
    },
  }
}

export interface EnvironmentAuxiliaryCacheStorage {
  loadServerConfig<T = unknown>(
    environmentId: EnvironmentId,
    validate?: (payload: unknown) => payload is T,
  ): Promise<T | null>
  saveServerConfig<T = unknown>(environmentId: EnvironmentId, config: T): Promise<boolean>
  removeServerConfig(environmentId: EnvironmentId): Promise<void>
  loadThread<T = unknown>(
    environmentId: EnvironmentId,
    threadId: string,
    validate?: (payload: unknown) => payload is T,
  ): Promise<T | null>
  saveThread<T = unknown>(environmentId: EnvironmentId, threadId: string, snapshot: T): Promise<boolean>
  removeThread(environmentId: EnvironmentId, threadId: string): Promise<void>
  loadVcsRefs<T = unknown>(
    environmentId: EnvironmentId,
    cwd: string,
    validate?: (payload: unknown) => payload is T,
  ): Promise<T | null>
  saveVcsRefs<T = unknown>(environmentId: EnvironmentId, cwd: string, refs: T): Promise<boolean>
  removeVcsRefs(environmentId: EnvironmentId, cwd: string): Promise<void>
  clearVcsRefs(environmentId: EnvironmentId): Promise<void>
  clearEnvironment(environmentId: EnvironmentId): Promise<void>
}

export function createBrowserEnvironmentCacheStorage(): EnvironmentAuxiliaryCacheStorage {
  return {
    loadServerConfig: (environmentId, validate) =>
      loadServerConfigCache(environmentId, validate ? { validate } : undefined),
    saveServerConfig: (environmentId, config) => saveServerConfigCache(environmentId, config),
    removeServerConfig: (environmentId) => removeServerConfigCache(environmentId),
    loadThread: (environmentId, threadId, validate) =>
      loadThreadSnapshotCache(environmentId, threadId, validate ? { validate } : undefined),
    saveThread: (environmentId, threadId, snapshot) =>
      saveThreadSnapshotCache(environmentId, threadId, snapshot),
    removeThread: (environmentId, threadId) => removeThreadSnapshotCache(environmentId, threadId),
    loadVcsRefs: (environmentId, cwd, validate) =>
      loadVcsRefsCache(environmentId, cwd, validate ? { validate } : undefined),
    saveVcsRefs: (environmentId, cwd, refs) => saveVcsRefsCache(environmentId, cwd, refs),
    removeVcsRefs: (environmentId, cwd) => removeVcsRefsCache(environmentId, cwd),
    clearVcsRefs: (environmentId) => clearVcsRefs(environmentId),
    clearEnvironment: (environmentId) => clearEnvironmentCache(environmentId),
  }
}

let globalShellGeneration = 0

function toTimestampMs(raw: string | number | undefined): number | null {
  if (typeof raw === 'number' && Number.isFinite(raw)) return raw
  if (typeof raw === 'string') {
    const parsed = Date.parse(raw)
    if (Number.isFinite(parsed)) return parsed
  }
  return null
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

/**
 * Per-environment 3-Tier `ShellStream` synchronizer:
 * - Pipelines `subscribe_shell` immediately on `supervisor.openingSession`, buffering all items
 *   in memory until `session.ready` verifies `hello.environmentId === expectedEnvironmentId`!
 * - Supports 3-tier resume (`events` <= 1000 & <= 8 MiB -> `changes` <= 50 dirty rows -> `snapshot`)
 *   via both WebSocket `subscribe_shell` and HTTP `GET /api/v1/shell?resumeFrom=<seq>`.
 * - Defers cache persistence until `waitUntilScrollIdle()` so list scrolling never stutters.
 */
export class EnvironmentShellController {
  readonly environmentId: EnvironmentId
  private readonly supervisor: EnvironmentSupervisor
  private readonly cache: ShellCacheStorage
  private readonly now: () => number

  private state: EnvironmentShellState = EMPTY_SHELL_STATE
  private origin: ShellCacheOrigin | undefined
  private activeSession: EnvironmentRpcSession | null = null
  private verifiedSession: EnvironmentRpcSession | null = null
  private bufferedOpeningItems: ShellStreamItem[] = []
  private awaitingSynchronized = false
  private awaitingSnapshot = false
  private httpSync: AbortController | null = null
  private attemptId = 0
  private watchdogTimer: ReturnType<typeof setTimeout> | null = null
  private unsubSessionFrame: (() => void) | null = null
  private unsubSupervisor: Array<() => void> = []
  private disposed = false

  private readonly cacheLifetime = new AbortController()
  private persistInFlight = false
  private pendingPersist: { snapshot: ShellSnapshot; origin?: ShellCacheOrigin } | null = null
  private readonly listeners = new Set<(state: EnvironmentShellState) => void>()

  constructor(options: {
    readonly environmentId: EnvironmentId
    readonly supervisor: EnvironmentSupervisor
    readonly cache?: ShellCacheStorage
    readonly now?: () => number
  }) {
    this.environmentId = options.environmentId
    this.supervisor = options.supervisor
    this.cache = options.cache ?? createBrowserShellCacheStorage()
    this.now = options.now ?? (() => Date.now())
  }

  async init(): Promise<void> {
    const cached = await this.cache.load(this.environmentId)
    if (this.disposed) return
    if (cached) {
      this.origin = cached.origin
      this.publish({
        ...this.state,
        snapshot: cached.snapshot,
        status: 'cached',
      })
    }

    this.unsubSupervisor.push(
      this.supervisor.subscribeOpeningSession((opening) => {
        if (opening) this.attachPipelinedSession(opening, false)
        else if (!this.supervisor.getSession()) this.handleDisconnected()
      }),
      this.supervisor.subscribeSession((live) => {
        if (live) {
          this.attachPipelinedSession(live, true)
        } else if (!this.supervisor.getOpeningSession()) {
          this.handleDisconnected()
        }
      }),
    )

    const currentOpening = this.supervisor.getOpeningSession()
    const currentLive = this.supervisor.getSession()
    if (currentLive) {
      this.attachPipelinedSession(currentLive, true)
    } else if (currentOpening) {
      this.attachPipelinedSession(currentOpening, false)
    }
  }

  getState = (): EnvironmentShellState => this.state

  getSnapshotTime(): number | undefined {
    return this.origin?.snapshotAt
  }

  subscribe = (listener: (state: EnvironmentShellState) => void): (() => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  captureCommandDispatch(): ShellCommandDispatch | undefined {
    const session = this.supervisor.getSession()
    if (!session) return undefined
    return { session, history: this.state.commandHistory }
  }

  private publish(next: EnvironmentShellState): void {
    if (this.disposed || next === this.state) return
    const snapshotChanged = next.snapshot !== this.state.snapshot
    this.state = next
    for (const listener of this.listeners) listener(next)
    if (snapshotChanged && next.snapshot) {
      this.enqueuePersist(next.snapshot, this.origin)
    }
  }

  private enqueuePersist(snapshot: ShellSnapshot, origin?: ShellCacheOrigin): void {
    this.pendingPersist = { snapshot, origin }
    if (this.persistInFlight) return
    this.persistInFlight = true
    void (async () => {
      try {
        while (this.pendingPersist && !this.disposed) {
          const item = this.pendingPersist
          this.pendingPersist = null
          try {
            await this.cache.save(this.environmentId, item.snapshot, item.origin, this.cacheLifetime.signal)
          } catch {
            // Cancellation or unavailable storage cannot invalidate live state.
          }
        }
      } finally {
        this.persistInFlight = false
      }
    })()
  }

  private handleDisconnected(): void {
    this.attemptId += 1
    this.httpSync?.abort()
    this.clearWatchdog()
    this.unsubSessionFrame?.()
    this.unsubSessionFrame = null
    this.activeSession = null
    this.verifiedSession = null
    this.bufferedOpeningItems = []
    this.awaitingSynchronized = false

    const fallbackStatus: EnvironmentShellStatus = this.state.snapshot ? 'cached' : 'empty'
    if (this.state.status !== fallbackStatus) {
      this.publish({ ...this.state, status: fallbackStatus })
    }
  }

  private attachPipelinedSession(session: EnvironmentRpcSession, alreadyReady: boolean): void {
    if (this.disposed) return

    // If this exact session was already pipelined during `openingSession`, promote verification!
    if (this.activeSession === session) {
      if (alreadyReady && this.verifiedSession !== session) {
        this.promoteVerifiedSession(session)
      }
      return
    }

    this.unsubSessionFrame?.()
    this.httpSync?.abort()
    this.clearWatchdog()
    this.activeSession = session
    this.verifiedSession = alreadyReady ? session : null
    this.bufferedOpeningItems = []
    this.awaitingSnapshot = false
    this.awaitingSynchronized = true
    const currentAttempt = ++this.attemptId

    this.publish({
      ...this.state,
      status: 'synchronizing',
      error: null,
    })

    const identity = deriveShellIdentity(session.prepared.descriptor)
    const resumeSequence =
      this.state.snapshot && canResumeShellFromCache(this.origin, identity, this.now())
        ? this.state.snapshot.snapshotSequence
        : undefined

    this.unsubSessionFrame = session.subscribeFrames((frame) => {
      if (this.activeSession !== session || this.attemptId !== currentAttempt) return
      const items = this.extractShellStreamItems(frame)
      if (items.length === 0) return

      // Buffer openingSession items until `session.ready` validates `environmentId`!
      if (this.verifiedSession !== session) {
        this.bufferedOpeningItems.push(...items)
        return
      }
      this.applyItems(items, identity, session)
    })

    // Pipeline `subscribe_shell` immediately over the socket without waiting for `hello` RTT!
    session.sendFrame({
      type: 'subscribe_shell',
      ...(resumeSequence !== undefined
        ? { resumeFrom: resumeSequence, afterSequence: resumeSequence }
        : {}),
    })

    if (alreadyReady) {
      this.armWatchdog(session, currentAttempt)
    } else {
      void session.ready.then(
        (hello) => {
          if (this.disposed || this.activeSession !== session || this.attemptId !== currentAttempt) {
            return
          }
          if (hello.environmentId && hello.environmentId !== this.environmentId) {
            // Wrong environment answered: discard buffered items without touching state or cache!
            this.bufferedOpeningItems = []
            this.handleDisconnected()
            return
          }
          this.promoteVerifiedSession(session)
        },
        () => {
          if (this.activeSession === session && this.attemptId === currentAttempt) {
            this.bufferedOpeningItems = []
          }
        },
      )
    }
  }

  private promoteVerifiedSession(session: EnvironmentRpcSession): void {
    if (this.verifiedSession === session) return
    this.verifiedSession = session
    const identity = deriveShellIdentity(session.prepared.descriptor)
    const buffered = this.bufferedOpeningItems
    this.bufferedOpeningItems = []
    if (buffered.length > 0) {
      this.applyItems(buffered, identity, session)
    }
    if (this.awaitingSynchronized) {
      this.armWatchdog(session, this.attemptId)
    }
  }

  private extractShellStreamItems(frame: Record<string, unknown>): ShellStreamItem[] {
    if (frame.type === 'shell_stream' && isRecord(frame.item) && typeof frame.item.kind === 'string') {
      const item = frame.item
      if (item.kind === 'snapshot' && isRecord(item.snapshot)) {
        return [
          {
            kind: 'snapshot',
            snapshot: normalizeShellSnapshot(item.snapshot),
            ...(Array.isArray(item.resolvedRepositoryIdentityRoots)
              ? {
                  resolvedRepositoryIdentityRoots:
                    item.resolvedRepositoryIdentityRoots as string[],
                }
              : {}),
          },
        ]
      }
      return [item as unknown as ShellStreamItem]
    }

    if (frame.type === 'shell_snapshot') {
      const snapSource = isRecord(frame.snapshot) ? frame.snapshot : frame
      const snapshot = normalizeShellSnapshot(snapSource)
      const items: ShellStreamItem[] = [{ kind: 'snapshot', snapshot }]
      if (frame.synchronized !== false) {
        const throughSequence =
          typeof frame.throughSequence === 'number'
            ? frame.throughSequence
            : typeof frame.sequence === 'number'
              ? frame.sequence
              : snapshot.snapshotSequence
        items.push({ kind: 'synchronized', throughSequence })
      }
      return items
    }

    if (frame.type === 'shell_events') {
      const rawEvents = Array.isArray(frame.events)
        ? frame.events
        : Array.isArray(frame.items)
          ? frame.items
          : []
      const deltas = rawEvents
        .map(normalizeShellStoredEvent)
        .filter((ev): ev is ShellStreamDeltaEvent => ev !== null)
      if (deltas.length !== rawEvents.length) return [{ kind: 'snapshot-required' }]
      const maxEventSeq = deltas.reduce((acc, d) => Math.max(acc, d.sequence), 0)
      const throughSequence =
        typeof frame.throughSequence === 'number'
          ? frame.throughSequence
          : typeof frame.sequence === 'number'
            ? frame.sequence
            : maxEventSeq > 0
              ? maxEventSeq
              : undefined
      const items: ShellStreamItem[] = [...deltas]
      if (frame.synchronized !== false) {
        items.push({ kind: 'synchronized', throughSequence })
      }
      return items
    }

    if (frame.type === 'shell_changes') {
      const rawRows = Array.isArray(frame.rows)
        ? frame.rows
        : Array.isArray(frame.changes)
          ? frame.changes
          : []
      const changes = rawRows
        .map(normalizeShellResolvedChangeRow)
        .filter((row): row is ShellDirtyAggregateChange => row !== null)
      if (changes.length !== rawRows.length ||
          (Array.isArray(frame.changes) && rawRows.length !== frame.changes.length)) {
        return [{ kind: 'snapshot-required' }]
      }
      const maxRowSeq = rawRows.reduce<number>((acc, r) => {
        if (isRecord(r) && typeof r.sequence === 'number') return Math.max(acc, r.sequence)
        return acc
      }, 0)
      const sequence =
        typeof frame.throughSequence === 'number'
          ? frame.throughSequence
          : typeof frame.sequence === 'number'
            ? frame.sequence
            : maxRowSeq
      const items: ShellStreamItem[] = []
      if (sequence > 0 || changes.length > 0) {
        items.push({ kind: 'changes', sequence: Math.max(1, sequence), changes })
      }
      if (frame.synchronized !== false) {
        items.push({
          kind: 'synchronized',
          throughSequence: sequence > 0 ? sequence : undefined,
        })
      }
      return items
    }

    if (frame.type === 'shell_event') {
      const normalized = normalizeShellStoredEvent(isRecord(frame.event) ? frame.event : frame)
      return normalized ? [normalized] : []
    }

    if (frame.type === 'shell_ancestor_backfill') {
      const ancestors = Array.isArray(frame.ancestors) ? frame.ancestors : []
      const sequence =
        typeof frame.sequence === 'number'
          ? frame.sequence
          : (this.state.snapshot?.snapshotSequence ?? 0) + 1
      const threads = ancestors.filter(isRecord).map(normalizeShellThreadRow)
      if (frame.wokenConversationId !== undefined) {
        return [{ kind: 'thread.ancestors', sequence, threads }]
      }
      // Legacy standalone backfills consume a single sequence for the whole batch.
      return [{
        kind: 'changes',
        sequence,
        changes: threads.map(row => ({
          entity: 'thread', id: row.id, location: row.archived ? 'archived' : 'active', row,
        })),
      }]
    }

    return []
  }

  /**
   * HTTP 3-tier fallback/bootstrap loader (`GET /api/v1/shell?resumeFrom=<seq>`):
   * Handles Tier 1 (`mode: "events"`), Tier 2 (`mode: "changes"` <= 50 dirty rows),
   * and Tier 3 (`mode: "snapshot"`).
   */
  async syncViaHttp(session?: EnvironmentRpcSession): Promise<void> {
    const targetSession = session ?? this.supervisor.getSession()
    if (this.disposed || !targetSession || targetSession !== this.verifiedSession) return
    this.httpSync?.abort()
    const request = new AbortController()
    this.httpSync = request
    const identity = deriveShellIdentity(targetSession.prepared.descriptor)
    const resumeFrom =
      this.state.snapshot && canResumeShellFromCache(this.origin, identity, this.now())
        ? this.state.snapshot.snapshotSequence
        : undefined
    const query = resumeFrom !== undefined ? `?resumeFrom=${resumeFrom}` : ''
    const timeout = setTimeout(() => request.abort(new DOMException('Shell read timed out', 'TimeoutError')), SHELL_READ_TIMEOUT_MS)
    try {
      const res = await targetSession.fetchAuthorized(`/api/v1/shell${query}`, { signal: request.signal })
      request.signal.throwIfAborted()
      if (!res.ok) {
        const detail = `Shell HTTP sync failed (${res.status})`
        if ([408, 500, 502, 503, 504].includes(res.status)) {
          throw new ConnectionTransientError({ reason: 'transport', detail, httpStatus: res.status })
        }
        throw new Error(detail)
      }
      const body: unknown = await res.json()
      request.signal.throwIfAborted()
      if (!isRecord(body) ||
          (body.mode !== 'events' && body.mode !== 'changes' && body.mode !== 'snapshot') ||
          (body.mode === 'snapshot' && !isRecord(body.snapshot)) || body.synchronized === false) {
        throw new Error('Invalid shell response')
      }
      if (body.environmentId && body.environmentId !== this.environmentId) {
        throw new Error('Mismatched shell environment')
      }

      const effectiveIdentity = typeof body.serverVersion === 'string'
        ? {
            serverVersion: body.serverVersion,
            databaseMigration: typeof body.dbMigration === 'string' || typeof body.dbMigration === 'number'
              ? body.dbMigration : null,
            omitIdleSubagents: identity?.omitIdleSubagents ?? true,
            omitOlderSettled: identity?.omitOlderSettled ?? true,
          }
        : identity
      // HTTP and WebSocket use the same host payload. In particular "changes"
      // describes dirty keys, while "rows" contains the actual replacement data.
      const items = this.extractShellStreamItems({ ...body, type: `shell_${body.mode}` })
      this.httpSync = null
      this.applyItems(items, effectiveIdentity, targetSession)
    } catch (err) {
      if (this.httpSync !== request || targetSession !== this.verifiedSession) return
      if (request.signal.reason?.name === 'TimeoutError') throw request.signal.reason
      if (!request.signal.aborted) throw err
    } finally {
      clearTimeout(timeout)
      if (this.httpSync === request) this.httpSync = null
    }
  }

  /** Public entry point for feeding items directly in state reducer / pipelining tests. */
  applyItems(
    items: ReadonlyArray<ShellStreamItem>,
    identity: ShellOriginIdentity | null,
    session?: EnvironmentRpcSession,
  ): void {
    if (this.disposed || (session && session !== this.verifiedSession)) return
    if (this.awaitingSnapshot) {
      // Old deltas can already be in transit when a full resubscribe is sent.
      const full = items.findIndex(item => item.kind === 'snapshot' && !item.resolvedRepositoryIdentityRoots)
      if (full === -1) return
      items = items.slice(full)
      this.awaitingSnapshot = false
    }
    const initial = this.state
    let next = initial
    let waiting = this.awaitingSynchronized
    let snapshotRequired = false
    let deltas: ShellStreamDeltaEvent[] = []
    const receivedAtMs = this.now()

    const flushDeltas = () => {
      if (deltas.length > 0 && !next.snapshot) snapshotRequired = true
      if (deltas.length > 0 && next.snapshot) {
        const applied = applyShellStreamEventsWithStatus(next.snapshot, deltas)
        if (applied.missingPatchTarget || applied.sequenceGap) {
          snapshotRequired = true
          deltas = []
          return
        }
        let seq = next.snapshot.snapshotSequence
        const appliedSeq = applied.snapshot.snapshotSequence
        let removedAt: Map<string, number> | undefined
        const restore = (id: string) => {
          if ((removedAt ?? next.removedAt).has(id)) {
            removedAt ??= new Map(next.removedAt)
            removedAt.delete(id)
          }
        }

        for (const delta of deltas) {
          if (delta.kind === 'thread.ancestors' || delta.sequence <= seq || delta.sequence > appliedSeq) continue
          if (delta.kind === 'thread.removed') {
            removedAt ??= new Map(next.removedAt)
            removedAt.set(delta.threadId, delta.sequence)
          } else if (delta.kind === 'changes') {
            for (const ch of delta.changes) {
              if (ch.entity !== 'thread') continue
              if (ch.row === null) {
                removedAt ??= new Map(next.removedAt)
                removedAt.set(ch.id, delta.sequence)
              } else restore(ch.id)
            }
          } else if (delta.kind === 'thread.updated') {
            restore(delta.thread.id)
            const ts = waiting ? null : toTimestampMs(delta.thread.updatedAt)
            if (ts !== null) observeServerTime(this.environmentId, ts, receivedAtMs)
          } else if (delta.kind === 'thread.patched' && !waiting) {
            const ts = toTimestampMs(delta.patch.updatedAt)
            if (ts !== null) observeServerTime(this.environmentId, ts, receivedAtMs)
          }
          seq = delta.sequence
        }

        next = {
          ...next,
          snapshot: applied.snapshot,
          removedAt: removedAt ?? next.removedAt,
          status: waiting ? 'synchronizing' : 'live',
          error: null,
        }
      }
      deltas = []
    }

    for (const item of items) {
      if (item.kind === 'snapshot-required') {
        snapshotRequired = true
        deltas = []
        break
      }
      if (item.kind !== 'snapshot' && item.kind !== 'synchronized') {
        deltas.push(item)
        continue
      }
      flushDeltas()
      if (snapshotRequired) break

      if (item.kind === 'synchronized') {
        if (!next.snapshot) {
          snapshotRequired = true
          break
        }
        if (item.throughSequence !== undefined && item.throughSequence > next.snapshot.snapshotSequence) {
          snapshotRequired = true
          break
        }
        waiting = false
        if (this.origin) {
          this.origin = { ...this.origin, snapshotAt: receivedAtMs }
        }
        next = {
          ...next,
          status: 'live',
          error: null,
          generation: next.generation === 0 ? ++globalShellGeneration : next.generation,
          ...(session && session !== next.commandHistory?.synchronizedSession
            ? { commandHistory: { ...next.commandHistory, synchronizedSession: session } }
            : {}),
        }
        continue
      }

      // `item.kind === 'snapshot'`
      const authoritative = item.resolvedRepositoryIdentityRoots === undefined
      // A late WS bootstrap can trail its successful HTTP fallback. A fresh
      // connection, by contrast, may legitimately report a restored database.
      if (authoritative && session && !waiting && next.snapshot &&
          item.snapshot.snapshotSequence < next.snapshot.snapshotSequence) continue
      const reused = authoritative
        ? reuseUnchangedThreadShells(next.snapshot, item.snapshot)
        : item.snapshot
      const merged = mergeShellSnapshotProjects(
        next.snapshot,
        reused,
        item.resolvedRepositoryIdentityRoots
          ? { resolvedRepositoryIdentityRoots: item.resolvedRepositoryIdentityRoots }
          : undefined,
      )
      if (authoritative) {
        this.origin = identity ? { ...identity, snapshotAt: receivedAtMs } : undefined
      }
      const nextGen = authoritative ? ++globalShellGeneration : next.generation
      const bootstrap = waiting && session !== next.commandHistory?.synchronizedSession
      const prevSeq = next.snapshot?.snapshotSequence
      const rewound =
        authoritative &&
        prevSeq !== undefined &&
        (merged.snapshotSequence < prevSeq ||
          (bootstrap && merged.snapshotSequence === prevSeq))

      next = {
        ...next,
        ...(rewound
          ? {
              commandHistory: {
                ...next.commandHistory,
                rewind: { generation: nextGen, session, bootstrap },
              },
            }
          : {}),
        snapshot: merged,
        status: waiting ? 'synchronizing' : 'live',
        error: null,
        generation: nextGen,
        removedAt: authoritative ? EMPTY_REMOVED_AT : next.removedAt,
      }
    }

    flushDeltas()
    if (snapshotRequired) {
      this.origin = undefined
      this.httpSync?.abort()
      if (session && this.activeSession === session) {
        this.awaitingSynchronized = true
        this.awaitingSnapshot = true
        this.publish({ ...initial, status: 'synchronizing', error: null })
        this.armWatchdog(session, this.attemptId)
        session.sendFrame({ type: 'subscribe_shell' })
      }
      return
    }

    this.awaitingSynchronized = waiting
    // Partial events received after a failed bootstrap are not a recovery.
    // Keep the warning and explicit retry action until the stream catches up.
    if (waiting && initial.error) {
      next = { ...next, status: initial.status, error: initial.error }
    }
    if (!waiting) {
      this.clearWatchdog()
      this.httpSync?.abort()
    }

    const prevAckedSeq = initial.snapshot?.snapshotSequence ?? 0
    const nextSeq = next.snapshot?.snapshotSequence ?? 0
    if (session && this.verifiedSession === session && nextSeq > prevAckedSeq) {
      session.sendFrame({
        type: 'shell_ack',
        _tag: 'ShellAck',
        sequence: nextSeq,
      })
    }

    this.publish(next)
  }

  /** An explicit refresh may retry a failed subscription without replacing the socket. */
  retrySynchronization(): void {
    const session = this.verifiedSession
    if (!session || !this.state.error || this.httpSync || this.disposed) return
    this.publish({ ...this.state, status: 'synchronizing', error: null })
    this.armWatchdog(session, this.attemptId, 'refresh')
  }

  private armWatchdog(
    session: EnvironmentRpcSession,
    attemptId: number,
    mode: 'initial' | 'retry' | 'refresh' = 'initial',
  ): void {
    this.clearWatchdog()
    const pending = () => !this.disposed && this.awaitingSynchronized &&
      this.verifiedSession === session && this.attemptId === attemptId
    this.watchdogTimer = setTimeout(() => {
      this.watchdogTimer = null
      if (!pending()) return
      void this.syncViaHttp(session).catch((err) => {
        if (!pending() || this.watchdogTimer !== null || this.httpSync) return
        const transient = err instanceof ConnectionTransientError || err instanceof TypeError ||
          (err instanceof DOMException && ['NetworkError', 'TimeoutError'].includes(err.name))
        if (transient && mode !== 'retry') {
          this.armWatchdog(session, attemptId, 'retry')
          return
        }
        // A late synchronized marker can still recover this session. Deltas
        // alone cannot establish that the cached directory is current.
        this.publish({
          ...this.state,
          status: this.state.snapshot ? 'cached' : 'empty',
          error: err instanceof Error ? err.message : 'Could not synchronize environment shell.',
        })
      })
    }, mode === 'initial' ? SHELL_SYNC_WATCHDOG_TIMEOUT_MS : mode === 'retry' ? SHELL_RETRY_DELAY_MS : 0)
  }

  private clearWatchdog(): void {
    if (this.watchdogTimer !== null) {
      clearTimeout(this.watchdogTimer)
      this.watchdogTimer = null
    }
  }

  dispose(options?: { forgetCache?: boolean }): void {
    if (this.disposed) return
    this.disposed = true
    this.handleDisconnected()
    this.cacheLifetime.abort()
    this.pendingPersist = null
    // Remove synchronously after aborting any deferred saves, before a new
    // authorization can reuse the same environment ID. Ordinary shutdown keeps it.
    if (options?.forgetCache) {
      this.state = EMPTY_SHELL_STATE
      this.cache.remove?.(this.environmentId)
    }
    for (const unsub of this.unsubSupervisor) unsub()
    this.unsubSupervisor = []
    this.listeners.clear()
  }
}
