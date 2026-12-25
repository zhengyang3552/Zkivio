import { hostKivioLinkApi, safeIsTauriRuntime } from '../api/environmentContracts'
import type { PeerInvitationInfo, PeerLinkSummary, PeerSettingsSnapshot } from '../api/peerHandoffContracts'
import { generateRpcCommandId } from '../api/remoteBridge'
import { useSyncExternalStore } from 'react'
import { invokeEmbedded } from './embeddedHost'
import { isLocalLoopbackHost, isSharedAddressSpaceHost, isTailnetHost } from './hostClassification'
import type { EnvironmentId } from './model'
import {
  getSharedEnvironmentRegistry,
  registerCloudAccountResetHook,
  type EnvironmentRegistry,
} from './registry'
import type { EnvironmentRpcSession } from './session'
import { matchesTarget } from './targetedCommand'

export type PeerAutoSyncPhase = 'idle' | 'syncing' | 'synced' | 'paused' | 'error'

export interface PeerAutoSyncStatus {
  readonly phase: PeerAutoSyncPhase
  readonly lastSyncedAt?: number
  readonly lastError?: string
  readonly attempts: number
}

export interface PeerLinkAutoSyncOptions {
  readonly isDesktopRuntime?: () => boolean
  readonly backoffMs?: readonly number[]
  readonly now?: () => number
}

const DEFAULT_BACKOFF_MS: readonly number[] = [5_000, 15_000, 45_000, 120_000]
const EXPIRY_SAFETY_MARGIN_MS = 60_000
const EMPTY_STATUS_MAP: Readonly<Record<EnvironmentId, PeerAutoSyncStatus>> = Object.freeze({})

function isFullAccess(access: string | undefined): boolean {
  if (!access) return false
  const norm = access.trim().toLowerCase()
  return norm === 'full_access' || norm === 'full-access'
}

function parseExpiryMs(expiresAt: string | number | undefined): number {
  if (typeof expiresAt === 'number' && Number.isFinite(expiresAt)) {
    return expiresAt < 1e12 ? expiresAt * 1000 : expiresAt
  }
  if (typeof expiresAt === 'string' && expiresAt.trim()) {
    const parsed = Date.parse(expiresAt)
    return Number.isFinite(parsed) ? parsed : 0
  }
  return 0
}

export function hasHealthyFullAccessLink(
  snapshot: PeerSettingsSnapshot | null | undefined,
  targetEnvironmentId: EnvironmentId,
  nowMs = Date.now(),
): boolean {
  const outgoing: readonly PeerLinkSummary[] = snapshot?.outgoing ?? []
  return outgoing.some(
    link =>
      link.environmentId === targetEnvironmentId &&
      isFullAccess(link.access) &&
      link.status === 'reachable' &&
      parseExpiryMs(link.expiresAt) > nowMs + EXPIRY_SAFETY_MARGIN_MS,
  )
}

/**
 * Filters & normalizes candidate peer URLs to match `kivio_work::peer_handoff::normalize_peer_base_url`:
 * allows `https://`, or `http://` strictly on loopback or Tailscale hosts, with no userinfo/query/hash.
 */
export function selectValidPeerUrls(
  rawUrls: readonly (string | null | undefined)[],
  options?: { readonly preferNonLoopback?: boolean; readonly excludeLoopback?: boolean },
): string[] {
  const nonLoopback: string[] = []
  const loopback: string[] = []
  const seen = new Set<string>()
  for (const raw of rawUrls) {
    if (typeof raw !== 'string') continue
    const trimmed = raw.trim()
    if (!trimmed) continue
    let parsed: URL
    try {
      parsed = new URL(trimmed)
    } catch {
      continue
    }
    if (parsed.protocol !== 'https:' && parsed.protocol !== 'http:') continue
    if (parsed.username || parsed.password || parsed.search || parsed.hash) continue
    const host = parsed.hostname
    if (!host) continue
    const isLoop = isLocalLoopbackHost(host)
    if (options?.excludeLoopback && isLoop) continue
    if (parsed.protocol === 'http:' && !isLoop && !isTailnetHost(host) && !isSharedAddressSpaceHost(host)) continue
    const normalized = parsed.toString().replace(/\/+$/, '')
    if (seen.has(normalized)) continue
    seen.add(normalized)
    if (options?.preferNonLoopback && isLoop) {
      loopback.push(normalized)
    } else {
      nonLoopback.push(normalized)
    }
  }
  return [...nonLoopback, ...loopback]
}

function getEligibleOwnerFullSession(
  registry: EnvironmentRegistry,
  environmentId: EnvironmentId,
): { primaryLocalId: EnvironmentId; primaryLabel: string; remoteLabel: string; session: EnvironmentRpcSession; generation: number } | null {
  const snapshot = registry.getSnapshot()
  const primaryLocalId = snapshot.primaryLocalEnvironmentId
  if (!primaryLocalId || !registry.isEmbeddedPrimaryLocal(primaryLocalId)) return null
  if (environmentId === primaryLocalId) return null

  const entry = snapshot.entries.find(item => item.target.environmentId === environmentId)
  if (!entry?.enabled) return null
  const state = snapshot.states[environmentId]
  if (state?.phase !== 'connected') return null

  const session = registry.getSupervisor(environmentId)?.getSession()
  if (!session || !matchesTarget(environmentId, session)) return null
  // Strict security gate: NEVER auto-sync for session_basic, scoped, or unverified sessions.
  if (session.getSessionTier?.() !== 'owner_full_device') return null

  const primaryEntry = snapshot.entries.find(item => item.target.environmentId === primaryLocalId)
  return {
    primaryLocalId,
    primaryLabel: primaryEntry?.target.label || 'Primary Host',
    remoteLabel: entry.target.label || environmentId,
    session,
    generation: state.generation,
  }
}

class PeerLinkAutoSyncCoordinator {
  private readonly inflight = new Map<
    EnvironmentId,
    { readonly promise: Promise<PeerAutoSyncStatus>; readonly forced: boolean }
  >()
  private readonly pausedByUser = new Set<EnvironmentId>()
  private readonly statuses = new Map<EnvironmentId, PeerAutoSyncStatus>()
  private readonly syncedGeneration = new Map<EnvironmentId, number>()
  private readonly failedAttempts = new Map<EnvironmentId, { generation: number; count: number }>()
  private readonly deferredDirectionB = new Set<EnvironmentId>()
  private readonly retryTimers = new Map<EnvironmentId, ReturnType<typeof setTimeout>>()
  private readonly listeners = new Set<() => void>()
  private readonly envGeneration = new Map<EnvironmentId, number>()
  private epoch = 0
  private snapshotCache: Readonly<Record<EnvironmentId, PeerAutoSyncStatus>> = EMPTY_STATUS_MAP

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  getSnapshot = (): Readonly<Record<EnvironmentId, PeerAutoSyncStatus>> => this.snapshotCache

  private emit(): void {
    const next: Record<EnvironmentId, PeerAutoSyncStatus> = {}
    for (const [id, status] of this.statuses) next[id] = status
    this.snapshotCache = next
    for (const listener of this.listeners) listener()
  }

  private setStatus(environmentId: EnvironmentId, status: PeerAutoSyncStatus): void {
    this.statuses.set(environmentId, status)
    this.emit()
  }

  private clearTimer(environmentId: EnvironmentId): void {
    const timer = this.retryTimers.get(environmentId)
    if (timer !== undefined) {
      clearTimeout(timer)
      this.retryTimers.delete(environmentId)
    }
  }

  private isCancelled(
    environmentId: EnvironmentId,
    capturedEpoch: number,
    capturedEnvGen: number,
  ): boolean {
    return (
      this.epoch !== capturedEpoch ||
      (this.envGeneration.get(environmentId) ?? 0) !== capturedEnvGen ||
      this.pausedByUser.has(environmentId)
    )
  }

  markUnlinked(environmentId: EnvironmentId): void {
    this.envGeneration.set(environmentId, (this.envGeneration.get(environmentId) ?? 0) + 1)
    this.pausedByUser.add(environmentId)
    this.syncedGeneration.delete(environmentId)
    this.failedAttempts.delete(environmentId)
    this.deferredDirectionB.delete(environmentId)
    this.clearTimer(environmentId)
    this.setStatus(environmentId, { phase: 'paused', attempts: 0 })
  }

  resetForAccountChange(): void {
    this.epoch += 1
    this.envGeneration.clear()
    for (const timer of this.retryTimers.values()) clearTimeout(timer)
    this.retryTimers.clear()
    this.pausedByUser.clear()
    this.statuses.clear()
    this.syncedGeneration.clear()
    this.failedAttempts.clear()
    this.deferredDirectionB.clear()
    this.snapshotCache = EMPTY_STATUS_MAP
    this.emit()
  }

  isPaused(environmentId: EnvironmentId): boolean {
    return this.pausedByUser.has(environmentId)
  }

  start(registry: EnvironmentRegistry, options: PeerLinkAutoSyncOptions = {}): () => void {
    const isDesktop = options.isDesktopRuntime ?? safeIsTauriRuntime
    if (!isDesktop()) return () => {}

    let disposed = false
    const scan = () => {
      if (disposed) return
      const snapshot = registry.getSnapshot()
      const primaryLocalId = snapshot.primaryLocalEnvironmentId
      if (!primaryLocalId || !registry.isEmbeddedPrimaryLocal(primaryLocalId)) return

      for (const entry of snapshot.entries) {
        const envId = entry.target.environmentId
        if (envId === primaryLocalId) continue
        if (this.pausedByUser.has(envId)) continue

        const eligible = getEligibleOwnerFullSession(registry, envId)
        if (!eligible) continue

        if (this.syncedGeneration.get(envId) === eligible.generation) continue
        if (this.deferredDirectionB.has(envId)) continue
        if (this.inflight.has(envId) || this.retryTimers.has(envId)) continue

        const prior = this.failedAttempts.get(envId)
        const backoff = options.backoffMs ?? DEFAULT_BACKOFF_MS
        if (prior && prior.generation === eligible.generation && prior.count >= backoff.length) {
          continue
        }

        void this.sync(registry, envId, { ...options, isDesktopRuntime: isDesktop, force: false })
      }
    }

    const unsubscribe = registry.subscribe(scan)
    const unsubAccount = registry.onCloudAccountChanged?.(() => {
      if (!disposed) this.resetForAccountChange()
    })
    let prevTunnelConnected = false
    let unsubHost: (() => void) | undefined
    void hostKivioLinkApi
      .subscribeChanged((snap) => {
        if (disposed) return
        const transitionedToConnected = snap.tunnelConnected && !prevTunnelConnected
        prevTunnelConnected = snap.tunnelConnected
        if (!snap.tunnelConnected) return
        let shouldScan = false
        if (this.deferredDirectionB.size > 0) {
          this.deferredDirectionB.clear()
          shouldScan = true
        }
        if (transitionedToConnected) {
          for (const [envId, status] of this.statuses) {
            if (status.phase === 'error' && !this.pausedByUser.has(envId)) {
              this.failedAttempts.delete(envId)
              this.clearTimer(envId)
              shouldScan = true
            }
          }
        }
        if (shouldScan) {
          scan()
        }
      })
      .then((fn) => {
        if (disposed) fn()
        else unsubHost = fn
      })
      .catch(() => {})
    scan()
    return () => {
      disposed = true
      this.epoch += 1
      unsubscribe()
      unsubAccount?.()
      unsubHost?.()
      for (const timer of this.retryTimers.values()) clearTimeout(timer)
      this.retryTimers.clear()
    }
  }

  async sync(
    registry: EnvironmentRegistry,
    environmentId: EnvironmentId,
    options: PeerLinkAutoSyncOptions & { readonly force?: boolean } = {},
  ): Promise<PeerAutoSyncStatus> {
    const isDesktop = options.isDesktopRuntime ?? safeIsTauriRuntime
    if (!isDesktop()) {
      return { phase: 'idle', attempts: 0 }
    }

    const existing = this.inflight.get(environmentId)
    if (existing) {
      if (!options.force || existing.forced) return existing.promise
      await existing.promise.catch(() => {})
      const afterExisting = this.statuses.get(environmentId)
      if (afterExisting?.phase === 'synced') return afterExisting
      const nextExisting = this.inflight.get(environmentId)
      if (nextExisting) return nextExisting.promise
    }

    if (options.force) {
      this.pausedByUser.delete(environmentId)
      this.syncedGeneration.delete(environmentId)
      this.failedAttempts.delete(environmentId)
      this.deferredDirectionB.delete(environmentId)
      this.clearTimer(environmentId)
    } else if (this.pausedByUser.has(environmentId)) {
      return { phase: 'paused', attempts: 0 }
    }

    const eligible = getEligibleOwnerFullSession(registry, environmentId)
    if (!eligible) {
      const status: PeerAutoSyncStatus = { phase: 'idle', attempts: 0 }
      if (options.force) {
        throw new Error('目标设备未处于全权在线连接状态')
      }
      return status
    }

    const { primaryLocalId, primaryLabel, remoteLabel, session, generation } = eligible
    const capturedEpoch = this.epoch
    const capturedEnvGen = this.envGeneration.get(environmentId) ?? 0
    const abortedStatus = (): PeerAutoSyncStatus => ({
      phase: this.pausedByUser.has(environmentId) ? 'paused' : 'idle',
      attempts: 0,
    })
    const now = options.now ?? Date.now
    const backoff = options.backoffMs ?? DEFAULT_BACKOFF_MS
    const prior = this.failedAttempts.get(environmentId)
    const attemptNumber = prior && prior.generation === generation ? prior.count + 1 : 1

    const run = (async (): Promise<PeerAutoSyncStatus> => {
      if (this.isCancelled(environmentId, capturedEpoch, capturedEnvGen)) return abortedStatus()
      this.setStatus(environmentId, { phase: 'syncing', attempts: attemptNumber })
      try {
        const [localList, remoteList] = await Promise.all([
          invokeEmbedded<PeerSettingsSnapshot>(registry, 'kivio_peer_settings', {
            action: { action: 'list' },
          }),
          session.invokeRpc<PeerSettingsSnapshot>('kivio_peer_settings', {
            action: { action: 'list' },
          }),
        ])
        if (this.isCancelled(environmentId, capturedEpoch, capturedEnvGen)) return abortedStatus()

        const currentNow = now()
        const localHasRemote = hasHealthyFullAccessLink(localList, environmentId, currentNow)
        const remoteHasLocal = hasHealthyFullAccessLink(remoteList, primaryLocalId, currentNow)

        let directionAError: string | null = null
        let directionBError: string | null = null
        let directionBDeferred = false

        // Direction A: PrimaryLocal -> Remote
        if (!localHasRemote) {
          try {
            const remoteInvite = await session.invokeRpc<PeerInvitationInfo>(
              'kivio_peer_settings',
              { action: { action: 'invite', access: 'full_access' } },
              { commandId: generateRpcCommandId() },
            )
            if (this.isCancelled(environmentId, capturedEpoch, capturedEnvGen)) return abortedStatus()
            const urls = selectValidPeerUrls(
              [
                session.prepared.tlsFingerprint ? null : session.prepared.httpBaseUrl,
                ...(remoteInvite.urls ?? []),
              ],
              { preferNonLoopback: true },
            )
            if (!urls.length) {
              throw new Error('No valid reachable peer URL for remote host')
            }
            await invokeEmbedded(registry, 'kivio_peer_settings', {
              action: {
                action: 'link',
                url: urls[0],
                ...(urls.length > 1 ? { alternate_urls: urls.slice(1) } : {}),
                pairing_code: remoteInvite.invitation,
                access: 'full_access',
                expected_environment_id: environmentId,
                expected_label: remoteInvite.label || remoteLabel,
              },
            })
            if (this.isCancelled(environmentId, capturedEpoch, capturedEnvGen)) return abortedStatus()
          } catch (error) {
            if (this.isCancelled(environmentId, capturedEpoch, capturedEnvGen)) return abortedStatus()
            directionAError = error instanceof Error ? error.message : String(error)
          }
        }

        // Direction B: Remote -> PrimaryLocal
        // Never send loopback addresses (127.0.0.1 / localhost / ::1) to a remote host —
        // on the remote machine they point to the remote host itself.
        if (!remoteHasLocal) {
          try {
            const localInvite = await invokeEmbedded<PeerInvitationInfo>(
              registry,
              'kivio_peer_settings',
              { action: { action: 'invite', access: 'full_access' } },
            )
            if (this.isCancelled(environmentId, capturedEpoch, capturedEnvGen)) return abortedStatus()
            const urls = selectValidPeerUrls(localInvite.urls ?? [], {
              excludeLoopback: true,
            })
            if (!urls.length) {
              this.deferredDirectionB.add(environmentId)
              if (options.force) {
                throw new Error('No reachable non-loopback peer URL for primary local host yet')
              }
              directionBDeferred = true
            } else {
              this.deferredDirectionB.delete(environmentId)
              await session.invokeRpc(
                'kivio_peer_settings',
                {
                  action: {
                    action: 'link',
                    url: urls[0],
                    ...(urls.length > 1 ? { alternate_urls: urls.slice(1) } : {}),
                    pairing_code: localInvite.invitation,
                    access: 'full_access',
                    expected_environment_id: primaryLocalId,
                    expected_label: localInvite.label || primaryLabel,
                  },
                },
                { commandId: generateRpcCommandId() },
              )
              if (this.isCancelled(environmentId, capturedEpoch, capturedEnvGen)) return abortedStatus()
            }
          } catch (error) {
            if (this.isCancelled(environmentId, capturedEpoch, capturedEnvGen)) return abortedStatus()
            directionBError = error instanceof Error ? error.message : String(error)
          }
        } else {
          this.deferredDirectionB.delete(environmentId)
        }

        if (this.isCancelled(environmentId, capturedEpoch, capturedEnvGen)) return abortedStatus()

        if (directionAError || directionBError) {
          const combinedError = [directionAError, directionBError].filter(Boolean).join('; ')
          throw new Error(combinedError)
        }

        if (directionBDeferred) {
          this.clearTimer(environmentId)
          const deferredStatus: PeerAutoSyncStatus = { phase: 'idle', attempts: 0 }
          this.setStatus(environmentId, deferredStatus)
          return deferredStatus
        }

        this.deferredDirectionB.delete(environmentId)
        this.syncedGeneration.set(environmentId, generation)
        this.failedAttempts.delete(environmentId)
        this.clearTimer(environmentId)
        const synced: PeerAutoSyncStatus = {
          phase: 'synced',
          lastSyncedAt: now(),
          attempts: attemptNumber,
        }
        this.setStatus(environmentId, synced)
        return synced
      } catch (error) {
        if (this.isCancelled(environmentId, capturedEpoch, capturedEnvGen)) {
          return abortedStatus()
        }
        const message = error instanceof Error ? error.message : String(error)
        this.failedAttempts.set(environmentId, { generation, count: attemptNumber })
        const failed: PeerAutoSyncStatus = {
          phase: 'error',
          lastError: message,
          attempts: attemptNumber,
        }
        this.setStatus(environmentId, failed)

        if (!this.isCancelled(environmentId, capturedEpoch, capturedEnvGen) && attemptNumber < backoff.length) {
          const delay = backoff[attemptNumber - 1]
          this.clearTimer(environmentId)
          const timer = setTimeout(() => {
            this.retryTimers.delete(environmentId)
            if (this.isCancelled(environmentId, capturedEpoch, capturedEnvGen)) return
            void this.sync(registry, environmentId, { ...options, force: false }).catch(() => {})
          }, delay)
          this.retryTimers.set(environmentId, timer)
        }
        if (options.force) throw error
        return failed
      }
    })()

    const task = run.finally(() => {
      if (this.inflight.get(environmentId)?.promise === task) {
        this.inflight.delete(environmentId)
      }
    })
    this.inflight.set(environmentId, { promise: task, forced: options.force === true })
    return task
  }

  resetForTest(): void {
    this.inflight.clear()
    this.resetForAccountChange()
  }
}

const sharedCoordinator = new PeerLinkAutoSyncCoordinator()
registerCloudAccountResetHook(() => sharedCoordinator.resetForAccountChange())

export function resetPeerLinkAutoSyncForAccountChange(): void {
  sharedCoordinator.resetForAccountChange()
}

export function startPeerLinkAutoSync(
  registry: EnvironmentRegistry = getSharedEnvironmentRegistry(),
  options?: PeerLinkAutoSyncOptions,
): () => void {
  return sharedCoordinator.start(registry, options)
}

export function syncPeerLinkForEnvironment(
  environmentId: EnvironmentId,
  options?: PeerLinkAutoSyncOptions & { readonly force?: boolean; readonly registry?: EnvironmentRegistry },
): Promise<PeerAutoSyncStatus> {
  return sharedCoordinator.sync(options?.registry ?? getSharedEnvironmentRegistry(), environmentId, options)
}

export function markPeerEnvironmentUnlinked(environmentId: EnvironmentId): void {
  sharedCoordinator.markUnlinked(environmentId)
}

export function isPeerEnvironmentSyncPaused(environmentId: EnvironmentId): boolean {
  return sharedCoordinator.isPaused(environmentId)
}

export function getPeerLinkAutoSyncSnapshot(): Readonly<Record<EnvironmentId, PeerAutoSyncStatus>> {
  return sharedCoordinator.getSnapshot()
}

export function usePeerLinkAutoSyncStatuses(): Readonly<Record<EnvironmentId, PeerAutoSyncStatus>> {
  return useSyncExternalStore(
    sharedCoordinator.subscribe,
    sharedCoordinator.getSnapshot,
    () => EMPTY_STATUS_MAP,
  )
}

export function resetPeerLinkAutoSyncForTest(): void {
  sharedCoordinator.resetForTest()
}
