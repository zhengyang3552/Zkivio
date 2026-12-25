import {
  browserClientStoreKey,
  clientPrivateStoreRead,
  clientPrivateStoreWrite,
  DEFAULT_KIVIO_LINK_PUBLIC_URL,
  desktopSshEnvironmentApi,
  fetchHostResourcesViaRpc,
  getPrimaryLocalBootstrap,
  hostKivioLinkApi,
  kivioLinkCloudApi,
  KivioLinkHttpError,
  normalizeTlsFingerprint,
  safeIsTauriRuntime,
  type DesktopSshEnvironmentTarget,
  type HostResourcesSnapshot,
  type KivioLinkCloudEnvironment,
  type KivioLinkCloudUser,
  type KivioLinkHostSnapshot,
} from '../api/environmentContracts'
import { normalizeSettingsSnapshot, type Settings, type SettingsSnapshot, type SettingsVersion } from '../api/tauri'
import { LinkSession, parseLinkSession, sameLogin, withLinkLock, type LinkCredentials } from './cloudSession'
import { invokeEmbedded } from './embeddedHost'
import {
  EnvironmentAuthorizationService,
  pinnedTlsProxyCacheKey,
  type CloudSessionIdentity,
} from './authorization'
import { createPersistentCredentialVault, serializeWrites, type CredentialVault } from './clientStore'
import { createConnectionDriver, type ConnectionDriver } from './driver'
import { normalizeBaseUrl, toWebSocketBaseUrl } from './hostClassification'
import {
  AVAILABLE_CONNECTION_STATE,
  ConnectionBlockedError,
  type ConnectionCatalogEntry,
  type ConnectionRoute,
  type EnvironmentId,
  type NetworkStatus,
  type SupervisorConnectionState,
} from './model'
import {
  connectionRouteId,
  connectionRoutes,
  entryWithLabel,
  entryWithRoutes,
  findRouteToSameAddress,
  hasKivioLinkRoute,
  isAllowedKivioLinkLearnedEndpoint,
  isRelayLearnedRoute,
  mergeLearnedRoutes,
  routesAfterRemoving,
  routesAfterSignOut,
  routeTlsFingerprint,
  upsertRoute,
} from './routes'
import {
  buildCachedServerConfig,
  isCachedServerConfig,
  type CachedServerConfig,
} from './session'
import { EnvironmentSupervisor, type WakeupReason } from './supervisor'
import {
  createBrowserEnvironmentCacheStorage,
  EMPTY_SHELL_STATE,
  EnvironmentShellController,
  type EnvironmentAuxiliaryCacheStorage,
  type EnvironmentShellState,
} from './shellState'

export type LoadBalancingWeightPreset = 'prefer' | 'normal' | 'less' | 'manual'

export const LOAD_BALANCING_PRESET_WEIGHTS: Readonly<Record<LoadBalancingWeightPreset, number>> = {
  prefer: 2.0,
  normal: 1.0,
  less: 0.35,
  manual: 0,
}

export function weightPresetFromNumber(weight: number | undefined): LoadBalancingWeightPreset {
  if (weight === undefined) return 'normal'
  if (weight <= 0) return 'manual'
  if (weight >= 1.5) return 'prefer'
  if (weight < 0.8) return 'less'
  return 'normal'
}

interface PersistedCatalogPayload {
  readonly entries: ConnectionCatalogEntry[]
  readonly removedRelayEnvironmentIds: string[]
}

function normalizeRelayUrl(url: string | null | undefined): string {
  return (url || DEFAULT_KIVIO_LINK_PUBLIC_URL).trim().replace(/\/+$/, '')
}

const globalCloudAccountResetHooks = new Set<() => void>()

export function registerCloudAccountResetHook(hook: () => void): () => void {
  globalCloudAccountResetHooks.add(hook)
  return () => {
    globalCloudAccountResetHooks.delete(hook)
  }
}

export interface EnvironmentRuntimeSnapshot {
  readonly defaultEnvironmentId: EnvironmentId
  readonly primaryLocalEnvironmentId: EnvironmentId | null
  readonly entries: ReadonlyArray<ConnectionCatalogEntry>
  readonly states: Readonly<Record<EnvironmentId, SupervisorConnectionState>>
  readonly cloudStatus?: 'ready' | 'expired' | 'offline' | 'unavailable'
  readonly cloudUser: KivioLinkCloudUser | null
  readonly cloudRelayUrl: string
  readonly cloudEnvironments: ReadonlyArray<KivioLinkCloudEnvironment>
  readonly removedRelayEnvironmentIds: ReadonlyArray<EnvironmentId>
  readonly hiddenCloudEnvironments: ReadonlyArray<KivioLinkCloudEnvironment>
  readonly weights: Readonly<Record<EnvironmentId, number>>
  readonly resources: Readonly<
    Record<EnvironmentId, { snapshot: HostResourcesSnapshot; receivedAt: number }>
  >
  readonly serverConfigs: Readonly<Record<EnvironmentId, CachedServerConfig>>
  readonly autoBalanceDrafts: boolean
}

export const CLOUD_DISCOVERY_POLL_FOREGROUND_MS = 15_000
export const CLOUD_DISCOVERY_POLL_BACKGROUND_MS = 60_000
export const CLOUD_DISCOVERY_SSE_FALLBACK_FOREGROUND_MS = 120_000
export const CLOUD_DISCOVERY_SSE_FALLBACK_BACKGROUND_MS = 180_000
export const CLOUD_EVENTS_DEBOUNCE_MS = 150
const CLOUD_EVENTS_BACKOFF_STEPS_MS = [1_000, 2_000, 4_000, 8_000, 15_000, 30_000] as const

export interface EnvironmentRegistryOptions {
  readonly vault?: CredentialVault
  readonly auth?: EnvironmentAuthorizationService
  readonly driver?: ConnectionDriver
  readonly envCache?: EnvironmentAuxiliaryCacheStorage
  readonly allowInsecureLearnedRoutes?: () => boolean
  readonly allowPinnedTlsRoutes?: () => boolean
}

export class EnvironmentRegistry {
  readonly vault: CredentialVault
  readonly auth: EnvironmentAuthorizationService
  readonly driver: ConnectionDriver
  private readonly envCache: EnvironmentAuxiliaryCacheStorage
  private readonly allowInsecureLearnedRoutes: () => boolean
  private readonly allowPinnedTlsRoutes: () => boolean

  private readonly entries = new Map<EnvironmentId, ConnectionCatalogEntry>()
  private readonly supervisors = new Map<EnvironmentId, EnvironmentSupervisor>()
  private readonly shellControllers = new Map<EnvironmentId, EnvironmentShellController>()
  private readonly states = new Map<EnvironmentId, SupervisorConnectionState>()
  private readonly platformManagedIds = new Set<EnvironmentId>()
  private readonly removedRelayIds = new Set<EnvironmentId>()
  private readonly weights = new Map<EnvironmentId, number>()
  private readonly resources = new Map<
    EnvironmentId,
    { snapshot: HostResourcesSnapshot; receivedAt: number }
  >()
  private readonly serverConfigs = new Map<EnvironmentId, CachedServerConfig>()
  private readonly serverConfigGeneration = new Map<EnvironmentId, number>()
  private readonly serverConfigHydrations = new Map<EnvironmentId, Promise<void>>()
  private readonly writeCatalog = serializeWrites()
  private readonly serializeCloud = serializeWrites()
  private writeCloud(task: () => Promise<void>) {
    return this.serializeCloud(() => withLinkLock(task))
  }
  private readonly writeWeights = serializeWrites()

  private primaryLocalEnvironmentId: EnvironmentId | null = null
  private reusedPrimaryDaemon = false
  private autoBalanceDrafts = false
  private relayGeneration = 0
  private account: LinkSession | null = null
  private discoveryTimer?: ReturnType<typeof setTimeout>
  private discovering = false
  private discoveryFailed = false
  private discoveryPendingAfterInFlight = false
  private cloudEventsAbort: AbortController | null = null
  private cloudEventsRetryTimer?: ReturnType<typeof setTimeout>
  private cloudEventsDebounceTimer?: ReturnType<typeof setTimeout>
  private cloudEventsConnected = false
  private cloudEventsUnsupported = false
  private cloudEventsFailures = 0
  private lastForegroundProbe = -Infinity

  private get cloudSession() {
    return this.account?.credentials ?? null
  }
  private cloudEnvironments: KivioLinkCloudEnvironment[] = []
  private networkStatus: NetworkStatus =
    typeof navigator !== 'undefined' && navigator.onLine === false ? 'offline' : 'online'
  private disposed = false
  private cloudRefresh = 0
  private startPromise: Promise<void> | null = null
  private snapshotCache: EnvironmentRuntimeSnapshot | null = null
  private readonly listeners = new Set<() => void>()
  private readonly browserSignOutListeners = new Set<() => void>()
  private readonly cloudAccountChangeListeners = new Set<
    (info: { readonly removedEnvironmentIds: ReadonlyArray<EnvironmentId> }) => void
  >()
  private unsubHostKivioLink?: () => void
  private hostBindingQueue: Promise<void> = Promise.resolve()
  private hostReconcileInFlight: {
    readonly generation: number
    readonly session: LinkCredentials
    readonly forced: boolean
    readonly promise: Promise<void>
  } | null = null
  private hostReconcileFailures = 0
  private hostReconcileBackoffUntil = 0
  private hostUnlinking = false
  private readonly lastCloudPresence = new Map<
    EnvironmentId,
    { readonly status: 'online' | 'offline'; readonly generation?: number | null; readonly endpointUrl?: string }
  >()

  constructor(options: EnvironmentRegistryOptions = {}) {
    this.vault = options.vault ?? createPersistentCredentialVault()
    this.auth =
      options.auth ??
      new EnvironmentAuthorizationService({
        vault: this.vault,
        getCloudSession: () => this.getCloudSessionIdentity(),
        authorizeCloud: operation => this.withCloudAccess(operation),
        clientLabel: safeIsTauriRuntime() ? 'Kivio Desktop' : 'Kivio Web',
        clientDeviceType: safeIsTauriRuntime() ? 'desktop' : 'unknown',
      })
    this.driver =
      options.driver ??
      createConnectionDriver({
        auth: this.auth,
        isReusingPrimaryDaemon: () => this.reusedPrimaryDaemon,
      })
    this.envCache = options.envCache ?? createBrowserEnvironmentCacheStorage()
    this.allowInsecureLearnedRoutes =
      options.allowInsecureLearnedRoutes ??
      (() => typeof window === 'undefined' || window.location?.protocol !== 'https:')
    this.allowPinnedTlsRoutes =
      options.allowPinnedTlsRoutes ?? (() => safeIsTauriRuntime())
  }

  private collectActivePinnedTlsKeys(): Set<string> {
    const active = new Set<string>()
    for (const entry of this.entries.values()) {
      for (const route of connectionRoutes(entry)) {
        if (route.profile?.kind !== 'DirectProfile') continue
        const fp = routeTlsFingerprint(route)
        if (!fp) continue
        const key = pinnedTlsProxyCacheKey(route.profile.httpBaseUrl, fp)
        if (key) active.add(key)
      }
    }
    return active
  }

  private getCloudSessionIdentity(): CloudSessionIdentity | null {
    if (!this.cloudSession?.accessToken) return null
    return {
      generation: this.relayGeneration,
      accountId: this.cloudSession.user.id,
      email: this.cloudSession.user.email,
      accessToken: this.cloudSession.accessToken,
      relayUrl: this.cloudSession.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL,
    }
  }

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  private notify(): void {
    this.snapshotCache = null
    for (const listener of this.listeners) listener()
  }

  getSnapshot = (): EnvironmentRuntimeSnapshot => {
    if (this.snapshotCache) return this.snapshotCache
    const statesObj: Record<EnvironmentId, SupervisorConnectionState> = {}
    for (const [id] of this.entries) {
      if (this.isEmbeddedPrimaryLocal(id)) {
        // Embedded in-process Tauri backend is always connected locally
        statesObj[id] = {
          desired: true,
          network: 'online',
          phase: 'connected',
          stage: null,
          attempt: 1,
          generation: 1,
          lastFailure: null,
          retryAt: null,
          activeRouteId: 'primary-local',
          refusedRouteIds: [],
        }
      } else {
        statesObj[id] = this.states.get(id) ?? AVAILABLE_CONNECTION_STATE
      }
    }
    const weightsObj: Record<EnvironmentId, number> = {}
    for (const [id, w] of this.weights) weightsObj[id] = w
    const resourcesObj: Record<
      EnvironmentId,
      { snapshot: HostResourcesSnapshot; receivedAt: number }
    > = {}
    for (const [id, res] of this.resources) resourcesObj[id] = res
    const serverConfigsObj: Record<EnvironmentId, CachedServerConfig> = {}
    for (const [id, cfg] of this.serverConfigs) serverConfigsObj[id] = cfg
    const removedRelayEnvironmentIds = Array.from(this.removedRelayIds)
    const hiddenCloudEnvironments = this.cloudEnvironments.filter(
      (env) =>
        env.environmentId !== this.primaryLocalEnvironmentId &&
        !this.platformManagedIds.has(env.environmentId) &&
        this.removedRelayIds.has(env.environmentId) &&
        !this.entries.has(env.environmentId),
    )

    this.snapshotCache = {
      // The launch host is derived from the catalog. Opening an entity never writes it.
      defaultEnvironmentId: this.primaryLocalEnvironmentId ??
        Array.from(this.entries.values()).find(e => e.enabled)?.target.environmentId ?? 'local',
      primaryLocalEnvironmentId: this.primaryLocalEnvironmentId,
      entries: Array.from(this.entries.values()),
      states: statesObj,
      cloudUser: this.cloudSession?.user ?? null,
      cloudStatus: this.account?.expired ? 'expired' : this.networkStatus === 'offline' ? 'offline'
        : this.discoveryFailed ? 'unavailable' : 'ready',
      cloudRelayUrl: this.cloudSession?.relayUrl ?? DEFAULT_KIVIO_LINK_PUBLIC_URL,
      cloudEnvironments: this.cloudEnvironments,
      removedRelayEnvironmentIds,
      hiddenCloudEnvironments,
      weights: weightsObj,
      resources: resourcesObj,
      serverConfigs: serverConfigsObj,
      autoBalanceDrafts: this.autoBalanceDrafts,
    }
    return this.snapshotCache
  }

  private isDesktopEmbeddedHost(): boolean {
    return safeIsTauriRuntime() && !this.reusedPrimaryDaemon
  }

  isEmbeddedPrimaryLocal(environmentId: EnvironmentId): boolean {
    return (
      environmentId === this.primaryLocalEnvironmentId &&
      safeIsTauriRuntime() &&
      !this.reusedPrimaryDaemon
    )
  }

  start(): Promise<void> {
    if (this.disposed) return Promise.reject(new DOMException('Registry disposed', 'AbortError'))
    this.startPromise ??= this.runStart().catch(error => {
      this.startPromise = null
      throw error
    })
    return this.startPromise
  }

  private async runStart(): Promise<void> {
    // No supervisors until all startup reads succeed. An IPC failure must
    // neither produce a half-started registry nor replace a saved catalog.
    const generation = this.relayGeneration
    const localBootstrap = safeIsTauriRuntime() ? await getPrimaryLocalBootstrap() : null
    if (this.disposed) return
    const [rawCatalog, rawLoadBal, rawCloud] = await Promise.all([
      clientPrivateStoreRead('catalog'),
      clientPrivateStoreRead('load_balancing'),
      clientPrivateStoreRead('cloud_session'),
    ])
    if (this.disposed) return
    if (localBootstrap) {
      const { environmentId: envId, label, httpBaseUrl, wsBaseUrl } = localBootstrap
      this.primaryLocalEnvironmentId = envId
      this.reusedPrimaryDaemon = localBootstrap.reusedDaemon
      this.platformManagedIds.add(envId)
      if (label?.trim()) {
        this.auth.setClientLabel(label)
      }

      const primaryEntry: ConnectionCatalogEntry = {
        target: {
          kind: 'PrimaryLocal',
          environmentId: envId,
          label,
          httpBaseUrl,
          wsBaseUrl,
        },
        profile: null,
        enabled: true,
        pinned: true,
        machine: localBootstrap.descriptor?.platform?.machine ?? undefined,
        alwaysOn: localBootstrap.descriptor?.alwaysOn ?? undefined,
      }
      this.entries.set(envId, primaryEntry)
      if (localBootstrap.descriptor) {
        this.recordLiveServerConfig(envId, buildCachedServerConfig(localBootstrap.descriptor))
      }
      if (this.reusedPrimaryDaemon) {
        this.ensureSupervisor(primaryEntry)
      }
    }

    if (rawLoadBal) {
      try {
        const parsed = JSON.parse(rawLoadBal) as {
          weights?: Record<string, number>
          autoBalanceDrafts?: boolean
        }
        if (parsed.weights) {
          for (const [k, v] of Object.entries(parsed.weights)) {
            if (typeof v === 'number' && Number.isFinite(v)) this.weights.set(k, v)
          }
        }
        if (typeof parsed.autoBalanceDrafts === 'boolean') {
          this.autoBalanceDrafts = parsed.autoBalanceDrafts
        }
      } catch {
        // Ignore corrupt load balancing settings
      }
    }

    if (rawCatalog) {
      try {
        const parsed = JSON.parse(rawCatalog) as Partial<PersistedCatalogPayload>
        for (const removedId of parsed.removedRelayEnvironmentIds ?? []) {
          this.removedRelayIds.add(removedId)
        }
        for (const entry of parsed.entries ?? []) {
          if (!this.platformManagedIds.has(entry.target.environmentId)) {
            this.entries.set(entry.target.environmentId, entry)
            this.ensureSupervisor(entry)
          }
        }
      } catch {
        // Ignore corrupt catalog
      }
    }

    if (rawCloud && generation === this.relayGeneration && !this.cloudSession) {
      const stored = parseLinkSession(rawCloud)
      if (stored) {
        this.replaceAccount(stored)
        this.discover()
        void this.reconcileLocalHostCloudBinding()
      }
    }

    if (safeIsTauriRuntime() && !this.unsubHostKivioLink) {
      void hostKivioLinkApi
        .subscribeChanged((snap) => {
          if (this.disposed) return
          const nextLabel = snap.label?.trim()
          if (nextLabel) {
            this.syncPrimaryLocalLabel(nextLabel)
          }
          if (
            !this.isDesktopEmbeddedHost() ||
            this.hostUnlinking ||
            !this.cloudSession ||
            this.account?.expired
          ) {
            return
          }
          if (snap.config.userDisabled) return
          const needsReconcile =
            !snap.linked ||
            snap.cloudUserId !== this.cloudSession.user.id ||
            !snap.config.enabled ||
            normalizeRelayUrl(snap.config.relayUrl) !== normalizeRelayUrl(this.cloudSession.relayUrl)
          if (needsReconcile) {
            void this.reconcileLocalHostCloudBinding()
          }
        })
        .then((unsub) => {
          if (this.disposed) unsub()
          else this.unsubHostKivioLink = unsub
        })
        .catch(() => {})
    }

    if (this.serverConfigHydrations.size > 0) {
      await Promise.allSettled([...this.serverConfigHydrations.values()])
      if (this.disposed) return
    }

    if (typeof window !== 'undefined') {
      window.addEventListener('online', this.onNetworkChange)
      window.addEventListener('focus', this.onVisibilityChange)
      window.addEventListener('pageshow', this.onVisibilityChange)
      window.addEventListener('offline', this.onNetworkChange)
      if (!safeIsTauriRuntime()) window.addEventListener('storage', this.onBrowserStorage)
      document.addEventListener('visibilitychange', this.onVisibilityChange)
    }

    this.notify()
  }

  onBrowserSignOut(listener: () => void): () => void {
    this.browserSignOutListeners.add(listener)
    return () => { this.browserSignOutListeners.delete(listener) }
  }

  onCloudAccountChanged(
    listener: (info: { readonly removedEnvironmentIds: ReadonlyArray<EnvironmentId> }) => void,
  ): () => void {
    this.cloudAccountChangeListeners.add(listener)
    return () => { this.cloudAccountChangeListeners.delete(listener) }
  }

  // The writer already changed credentials and the catalog. Other tabs must
  // discard the old leases without writing back their stale copy or changing
  // which host an unrelated tab is viewing.
  private readonly onBrowserStorage = (event: StorageEvent) => {
    if (this.disposed || (event.storageArea && event.storageArea !== window.localStorage)) return
    const catalog = browserClientStoreKey('catalog')
    const account = browserClientStoreKey('cloud_session')
    const credentials = browserClientStoreKey('credentials')
    if (event.key === null || ((event.key === catalog || event.key === credentials) && event.newValue === null)) {
      const listeners = [...this.browserSignOutListeners]
      this.dispose(true)
      for (const listener of listeners) listener()
      return
    }
    if (event.key !== account && event.key !== catalog) return
    if (event.key === account) {
      const next = parseLinkSession(event.newValue)
      if (this.cloudSession && next && sameLogin(this.cloudSession, next)) {
        // Token rotation in a sibling tab is not a change of account.
        Object.assign(this.cloudSession, next)
        return
      }
      this.relayGeneration++
      this.replaceAccount(next)
      this.cloudEnvironments = []
      this.broadcastWakeup('credentials-changed')
      this.discover()
      this.notify()
      return
    }
    let saved: PersistedCatalogPayload
    try {
      saved = JSON.parse(event.newValue!) as PersistedCatalogPayload
      if (!Array.isArray(saved?.entries) || saved.entries.some(entry => !entry?.target?.environmentId)) return
    } catch {
      return
    }
    const next = new Map(saved.entries.map(entry => [entry.target.environmentId, entry]))
    this.removedRelayIds.clear()
    for (const id of saved.removedRelayEnvironmentIds ?? []) this.removedRelayIds.add(id)
    for (const [id, entry] of this.entries) {
      if (!next.has(id)) this.detachRoutes(entry, [], false)
    }
    for (const [id, entry] of next) {
      if (JSON.stringify(this.entries.get(id)) === JSON.stringify(entry)) continue
      this.entries.set(id, entry)
      this.ensureSupervisor(entry)
    }
    this.notify()
  }

  private readonly onNetworkChange = (event: Event) => {
    this.handleBrowserNetwork(event.type === 'online' ? 'online' : 'offline')
  }

  private readonly onVisibilityChange = () => {
    if (document.visibilityState === 'visible') {
      // Restoring a desktop window can emit pageshow, visibility and focus
      // together, or just focus. Check one time per foreground burst.
      const now = Date.now()
      if (now >= this.lastForegroundProbe && now - this.lastForegroundProbe < 5_000) return
      this.lastForegroundProbe = now
      this.discover()
      this.ensureCloudEventStream()
      if (this.networkStatus === 'online') {
        void this.reconcileLocalHostCloudBinding()
      }
      this.broadcastWakeup('application-active-probe')
    } else {
      this.scheduleDiscoveryTimer()
    }
  }

  private handleBrowserNetwork(status: NetworkStatus): void {
    this.networkStatus = status
    if (status === 'online') {
      this.ensureCloudEventStream()
      this.discover()
      void this.reconcileLocalHostCloudBinding()
    } else {
      clearTimeout(this.discoveryTimer)
      this.discoveryTimer = undefined
      this.stopCloudEventStream(false)
    }
    this.notify()
    for (const sup of this.supervisors.values()) {
      sup.setNetworkStatus(status)
    }
  }

  broadcastWakeup(reason: WakeupReason): void {
    for (const sup of this.supervisors.values()) {
      void sup.wakeup(reason)
    }
  }

  private hasOtherAvailableEnvironments(excludeId: EnvironmentId): boolean {
    for (const [id, entry] of this.entries) {
      if (id === excludeId || !entry.enabled) continue
      if (entry.target.kind === 'PrimaryLocal' && safeIsTauriRuntime()) return true
      const state = this.states.get(id)
      if (state?.phase === 'connected' || state?.phase === 'connecting') return true
    }
    return false
  }

  private ensureSupervisor(entry: ConnectionCatalogEntry): EnvironmentSupervisor {
    const envId = entry.target.environmentId
    const existing = this.supervisors.get(envId)
    if (existing) {
      existing.updateEntry(entry)
      return existing
    }
    const supervisor: EnvironmentSupervisor = new EnvironmentSupervisor({
      entry,
      driver: this.driver,
      initialNetwork: this.networkStatus,
      hasOtherAvailableEnvironments: () => this.hasOtherAvailableEnvironments(envId),
      onLearnRoutes: async ({ activeRoute, reported }) => {
        if (supervisor !== this.supervisors.get(envId)) return null
        const current = this.entries.get(envId)
        if (!current) return null
        const merged = mergeLearnedRoutes({
          entry: current,
          activeRoute,
          reported,
          allowInsecure: this.allowInsecureLearnedRoutes(),
          allowPinnedTls: this.allowPinnedTlsRoutes(),
        })
        if (!merged) return null
        const nextEntry = entryWithRoutes(current, merged)
        this.entries.set(envId, nextEntry)
        void this.auth.releaseUnusedPinnedTlsProxies(this.collectActivePinnedTlsKeys()).catch(() => {})
        this.notify()
        await this.persistCatalog()
        return supervisor === this.supervisors.get(envId) ? this.entries.get(envId) ?? null : null
      },
      onHostMetadata: async (descriptor) => {
        if (supervisor !== this.supervisors.get(envId)) return null
        const current = this.entries.get(envId)
        if (!current) return null
        if (descriptor.environmentId === envId) {
          const existing = this.serverConfigs.get(envId)
          const liveConfig = buildCachedServerConfig(descriptor, {
            protocolVersion: descriptor.protocolVersion ?? existing?.protocolVersion ?? 1,
            ...(existing?.ackWindow !== undefined ? { ackWindow: existing.ackWindow } : {}),
            ...(existing?.workspaceWatch !== undefined
              ? { workspaceWatch: existing.workspaceWatch }
              : {}),
          })
          this.recordLiveServerConfig(envId, liveConfig)
        }
        const { label, platform } = descriptor
        const machine = platform?.machine || current.machine
        const nextLabel = label || current.target.label
        if (current.target.label === nextLabel && current.machine === machine) return null
        const nextEntry = { ...entryWithLabel(current, nextLabel), machine }
        this.entries.set(envId, nextEntry)
        this.notify()
        await this.persistCatalog()
        return supervisor === this.supervisors.get(envId) ? this.entries.get(envId) ?? null : null
      },
    })
    this.states.set(envId, supervisor.getState())
    supervisor.subscribeState((nextState) => {
      this.states.set(envId, nextState)
      this.notify()
    })
    supervisor.subscribeSession((liveSession) => {
      if (!liveSession) return
      void liveSession.ready.then(
        (hello) => {
          if (this.disposed || this.supervisors.get(envId)?.getSession() !== liveSession) return
          if (hello.environmentId && hello.environmentId !== envId) return
          const descriptor = liveSession.prepared.descriptor
          if (descriptor && descriptor.environmentId === envId) {
            this.recordLiveServerConfig(envId, buildCachedServerConfig(descriptor, hello))
            return
          }
          const sessionConfig = liveSession.getServerConfig?.()
          if (sessionConfig && sessionConfig.environmentId === envId) {
            this.recordLiveServerConfig(envId, sessionConfig)
          }
        },
        () => {},
      )
    })
    this.supervisors.set(envId, supervisor)
    const shellController = new EnvironmentShellController({
      environmentId: envId,
      supervisor,
    })
    this.shellControllers.set(envId, shellController)
    void shellController.init().catch(() => {})
    void this.ensureServerConfigHydrated(envId)
    return supervisor
  }

  private bumpServerConfigGeneration(environmentId: EnvironmentId): number {
    const next = (this.serverConfigGeneration.get(environmentId) ?? 0) + 1
    this.serverConfigGeneration.set(environmentId, next)
    return next
  }

  private ensureServerConfigHydrated(environmentId: EnvironmentId): Promise<void> {
    if (this.serverConfigs.has(environmentId)) return Promise.resolve()
    const existing = this.serverConfigHydrations.get(environmentId)
    if (existing) return existing
    const generation = this.serverConfigGeneration.get(environmentId) ?? 0
    const promise = (async () => {
      let cached: CachedServerConfig | null = null
      try {
        cached = await this.envCache.loadServerConfig(environmentId, isCachedServerConfig)
      } catch {
        return
      }
      if (
        this.disposed ||
        !this.entries.has(environmentId) ||
        (this.serverConfigGeneration.get(environmentId) ?? 0) !== generation
      ) {
        return
      }
      if (!cached) return
      if (cached.environmentId !== environmentId) {
        void this.envCache.removeServerConfig(environmentId).catch(() => {})
        return
      }
      this.serverConfigs.set(environmentId, cached)
      this.notify()
    })().finally(() => {
      if (this.serverConfigHydrations.get(environmentId) === promise) {
        this.serverConfigHydrations.delete(environmentId)
      }
    })
    this.serverConfigHydrations.set(environmentId, promise)
    return promise
  }

  private recordLiveServerConfig(
    environmentId: EnvironmentId,
    config: CachedServerConfig,
  ): void {
    if (this.disposed || !this.entries.has(environmentId) || config.environmentId !== environmentId) {
      return
    }
    this.bumpServerConfigGeneration(environmentId)
    this.serverConfigs.set(environmentId, config)
    this.notify()
    void this.envCache.saveServerConfig(environmentId, config).catch(() => {})
  }

  private clearServerConfig(environmentId: EnvironmentId, forgetPersisted: boolean): void {
    this.bumpServerConfigGeneration(environmentId)
    this.serverConfigs.delete(environmentId)
    this.serverConfigHydrations.delete(environmentId)
    if (forgetPersisted) {
      void this.envCache.removeServerConfig(environmentId).catch(() => {})
    }
  }

  private async persistCatalog(): Promise<void> {
    const persistedEntries = Array.from(this.entries.values()).filter(
      (entry) => !this.platformManagedIds.has(entry.target.environmentId),
    )
    const payload: PersistedCatalogPayload = {
      entries: persistedEntries,
      removedRelayEnvironmentIds: Array.from(this.removedRelayIds),
    }
    const serialized = JSON.stringify(payload)
    await this.writeCatalog(async () => {
      if (!this.disposed) await clientPrivateStoreWrite('catalog', serialized)
    })
  }

  private async persistLoadBalancing(): Promise<void> {
    const weights: Record<string, number> = {}
    for (const [k, v] of this.weights) weights[k] = v
    const serialized = JSON.stringify({ weights, autoBalanceDrafts: this.autoBalanceDrafts })
    await this.writeWeights(() => clientPrivateStoreWrite('load_balancing', serialized))
  }

  getShellController(environmentId: EnvironmentId): EnvironmentShellController | undefined {
    return this.shellControllers.get(environmentId)
  }

  getShellState(environmentId: EnvironmentId): EnvironmentShellState {
    return this.shellControllers.get(environmentId)?.getState() ?? EMPTY_SHELL_STATE
  }

  getSupervisor(environmentId: EnvironmentId): EnvironmentSupervisor | undefined {
    return this.supervisors.get(environmentId)
  }

  getServerConfig(environmentId: EnvironmentId): CachedServerConfig | null {
    return this.serverConfigs.get(environmentId) ?? null
  }

  async setLoadBalancingWeight(environmentId: EnvironmentId, weight: number): Promise<void> {
    this.weights.set(environmentId, weight)
    await this.persistLoadBalancing()
    this.notify()
  }

  async setAutoBalanceDrafts(enabled: boolean): Promise<void> {
    this.autoBalanceDrafts = enabled
    await this.persistLoadBalancing()
    this.notify()
  }

  async refreshHostResources(): Promise<void> {
    const tasks: Array<Promise<void>> = []
    for (const [envId, entry] of this.entries) {
      if (!entry.enabled) continue
      if (this.isEmbeddedPrimaryLocal(envId)) {
        tasks.push(
          fetchHostResourcesViaRpc().then((snap) => {
            if (snap && !this.disposed) {
              this.resources.set(envId, { snapshot: snap, receivedAt: Date.now() })
            }
          }),
        )
        continue
      }
      const session = this.supervisors.get(envId)?.getSession()
      if (!session) continue
      tasks.push(
        fetchHostResourcesViaRpc((cmd, args) => session.invokeRpc(cmd, args)).then((snap) => {
          if (snap && this.supervisors.get(envId)?.getSession() === session) {
            this.resources.set(envId, { snapshot: snap, receivedAt: Date.now() })
          }
        }),
      )
    }
    await Promise.allSettled(tasks)
    this.notify()
  }

  /**
   * Pairs a direct HTTP/HTTPS route using a 5-minute pairing code (or `#pair=` link).
   */
  async pairDirectEnvironment(input: {
    readonly httpBaseUrl: string
    readonly pairingCode: string
    readonly tlsFingerprint?: string
    readonly clientLabel?: string
    readonly expectedEnvironmentId?: EnvironmentId
    readonly pairedOverKivioLink?: {
      readonly generation: number
      readonly learnedRouteId: string
    }
  }): Promise<ConnectionCatalogEntry> {
    const expected = input.expectedEnvironmentId && this.supervisors.get(input.expectedEnvironmentId)
    const base = normalizeBaseUrl(input.httpBaseUrl)
    const wsBase = toWebSocketBaseUrl(base)
    const tlsFingerprint = normalizeTlsFingerprint(input.tlsFingerprint)
    const exchanged = await this.auth.exchangeDirectPairingCode({
      httpBaseUrl: base,
      pairingCode: input.pairingCode,
      ...(tlsFingerprint ? { tlsFingerprint } : {}),
      clientLabel: input.clientLabel,
      expectedEnvironmentId: input.expectedEnvironmentId,
    })
    const envId = exchanged.descriptor.environmentId
    const label = exchanged.descriptor.label
    const connectionId = `direct:${envId}:${base.replace(/\/+$/, '')}`

    const incomingRoute: ConnectionRoute = {
      target: {
        kind: 'Direct',
        environmentId: envId,
        label,
        connectionId,
      },
      profile: {
        kind: 'DirectProfile',
        connectionId,
        environmentId: envId,
        label,
        httpBaseUrl: base,
        wsBaseUrl: wsBase,
        ...(tlsFingerprint ? { tlsFingerprint } : {}),
        ...(input.pairedOverKivioLink ? { pairedOver: 'kivio-link' } : {}),
      },
    }

    if (input.pairedOverKivioLink) {
      if (input.pairedOverKivioLink.generation !== this.relayGeneration) {
        throw new ConnectionBlockedError({
          reason: 'authentication',
          detail: 'Kivio Link account changed during direct pairing.',
        })
      }
      const entry = this.entries.get(envId)
      const existingRoutes = entry ? connectionRoutes(entry) : []
      const sameAddr = findRouteToSameAddress(existingRoutes, incomingRoute)
      if (
        !sameAddr ||
        connectionRouteId(sameAddr.target) !== input.pairedOverKivioLink.learnedRouteId ||
        !isRelayLearnedRoute(sameAddr)
      ) {
        throw new ConnectionBlockedError({
          reason: 'configuration',
          detail: 'This learned route changed or was removed while pairing.',
        })
      }
    }

    if (this.disposed) throw new DOMException('Registry disposed', 'AbortError')
    const supervisor = this.supervisors.get(envId)
    if (expected && expected !== supervisor) throw new DOMException('Pairing target changed', 'AbortError')
    const previousCredential = await this.vault.getDirect(connectionId)
    if (this.disposed || supervisor !== this.supervisors.get(envId)) {
      throw new DOMException('Pairing target changed', 'AbortError')
    }
    await this.vault.putDirect(connectionId, exchanged.credential, previousCredential ?? undefined)
    if (this.disposed || supervisor !== this.supervisors.get(envId) ||
      (input.pairedOverKivioLink && input.pairedOverKivioLink.generation !== this.relayGeneration)) {
      await this.vault.removeDirect(connectionId, exchanged.credential)
      throw new DOMException('Pairing target changed', 'AbortError')
    }

    const previous = this.entries.get(envId)
    let nextEntry: ConnectionCatalogEntry
    if (previous) {
      const existingRoutes = connectionRoutes(previous)
      const sameAddr = findRouteToSameAddress(existingRoutes, incomingRoute)
      const filtered = existingRoutes.filter(
        (r) =>
          r !== sameAddr ||
          connectionRouteId(r.target) === connectionRouteId(incomingRoute.target),
      )
      nextEntry = entryWithLabel(
        entryWithRoutes(previous, upsertRoute(filtered, incomingRoute)),
        label,
      )
    } else {
      nextEntry = {
        target: incomingRoute.target,
        profile: incomingRoute.profile,
        enabled: true,
        alwaysOn: exchanged.descriptor.alwaysOn ?? undefined,
      }
    }

    const machine = exchanged.descriptor.platform?.machine
    if (machine) nextEntry = { ...nextEntry, machine }
    const wasRemoved = this.removedRelayIds.delete(envId)
    this.entries.set(envId, nextEntry)
    try {
      await this.persistCatalog()
    } catch (error) {
      if (this.entries.get(envId) === nextEntry) {
        if (previous) this.entries.set(envId, previous)
        else this.entries.delete(envId)
        if (wasRemoved) this.removedRelayIds.add(envId)
        this.notify()
        if (previousCredential) {
          await this.vault.putDirect(connectionId, previousCredential, exchanged.credential)
        } else {
          await this.vault.removeDirect(connectionId, exchanged.credential)
        }
      }
      throw error
    }
    if (this.disposed || this.entries.get(envId) !== nextEntry) {
      throw new DOMException('Pairing target changed', 'AbortError')
    }
    this.recordLiveServerConfig(envId, buildCachedServerConfig(exchanged.descriptor))
    this.ensureSupervisor(nextEntry).retryNow()
    this.notify()
    return nextEntry
  }

  /**
   * 1-Click Direct Route Pairing (`bindToSessionKey`):
   * Over an active `Kivio Link` session, asks the host to mint a one-time pairing code
   * cryptographically bound to this device's DPoP key thumbprint, then immediately redeems
   * it on the learned LAN/Tailscale URL and marks `pairedOver: "kivio-link"`.
   */
  async pairLearnedRouteDirectly(
    environmentId: EnvironmentId,
    learnedRouteId: string,
  ): Promise<ConnectionCatalogEntry> {
    const entry = this.entries.get(environmentId)
    if (!entry) throw new Error(`Environment ${environmentId} is not registered.`)
    const route = connectionRoutes(entry).find(
      (r) => connectionRouteId(r.target) === learnedRouteId,
    )
    if (!route || route.profile?.kind !== 'DirectProfile' || !isRelayLearnedRoute(route)) {
      throw new Error('Route is not a Kivio Link learned direct route.')
    }
    if (
      !isAllowedKivioLinkLearnedEndpoint(
        route.profile.httpBaseUrl,
        route.profile.network === 'tailscale',
      )
    ) {
      throw new ConnectionBlockedError({
        reason: 'configuration',
        detail:
          'Refusing to pair a Kivio Link learned direct route over plain HTTP outside Tailscale. Use HTTPS or Tailscale instead.',
      })
    }
    const session = this.supervisors.get(environmentId)?.getSession()
    if (!session) {
      throw new Error('Connect to the host first before pairing a direct route.')
    }
    const currentGen = this.relayGeneration
    const pairing = await session.invokeRpc<{ code: string }>('remote_web_create_pairing', {
      preferredBaseUrl: route.profile.httpBaseUrl,
      bindToSessionKey: true,
    })
    if (session !== this.supervisors.get(environmentId)?.getSession() || currentGen !== this.relayGeneration) {
      throw new DOMException('Pairing target changed', 'AbortError')
    }
    const tlsFingerprint = routeTlsFingerprint(route)
    return this.pairDirectEnvironment({
      httpBaseUrl: route.profile.httpBaseUrl,
      pairingCode: pairing.code,
      ...(tlsFingerprint ? { tlsFingerprint } : {}),
      expectedEnvironmentId: environmentId,
      pairedOverKivioLink: {
        generation: currentGen,
        learnedRouteId,
      },
    })
  }

  /**
   * Connects and registers a Desktop-managed SSH environment.
   */
  async addSshEnvironment(target: DesktopSshEnvironmentTarget): Promise<ConnectionCatalogEntry> {
    const lease = await desktopSshEnvironmentApi.connect(target)
    const supervisor = this.supervisors.get(lease.environmentId)
    if (!this.disposed && lease.bearerToken) {
      await this.vault.putDirect(lease.connectionId, {
        kind: 'BearerCredential',
        token: lease.bearerToken,
      })
    }
    if (this.disposed || supervisor !== this.supervisors.get(lease.environmentId)) {
      await desktopSshEnvironmentApi.disconnect(lease.connectionId).catch(() => {})
      throw new DOMException('SSH target changed', 'AbortError')
    }
    const sshRoute: ConnectionRoute = {
      target: {
        kind: 'Ssh',
        environmentId: lease.environmentId,
        label: lease.label,
        connectionId: lease.connectionId,
      },
      profile: {
        kind: 'SshProfile',
        connectionId: lease.connectionId,
        environmentId: lease.environmentId,
        label: lease.label,
        target: lease.target,
      },
    }
    const previous = this.entries.get(lease.environmentId)
    const nextEntry: ConnectionCatalogEntry = previous
      ? entryWithLabel(
          entryWithRoutes(previous, upsertRoute(connectionRoutes(previous), sshRoute)),
          lease.label,
        )
      : {
          target: sshRoute.target,
          profile: sshRoute.profile,
          enabled: true,
        }
    this.entries.set(lease.environmentId, nextEntry)
    this.ensureSupervisor(nextEntry)
    await this.persistCatalog()
    this.notify()
    return nextEntry
  }

  async reorderRoutes(environmentId: EnvironmentId, routeIds: ReadonlyArray<string>): Promise<void> {
    if (this.platformManagedIds.has(environmentId)) return
    const entry = this.entries.get(environmentId)
    if (!entry) return
    const current = connectionRoutes(entry)
    const byId = new Map(current.map((r) => [connectionRouteId(r.target), r]))
    if (routeIds.length !== current.length || new Set(routeIds).size !== current.length || !routeIds.every((id) => byId.has(id))) return
    const ordered = routeIds.map((id) => byId.get(id)!)
    const nextEntry = entryWithRoutes(entry, ordered)
    this.entries.set(environmentId, nextEntry)
    this.ensureSupervisor(nextEntry)
    await this.persistCatalog()
    this.notify()
  }

  // Remove live state before awaiting I/O. Cleanup of an old route must never
  // remove a newly paired environment which happens to reuse the same ID.
  private detachRoutes(
    entry: ConnectionCatalogEntry, remaining: ReadonlyArray<ConnectionRoute>, persistRemoval = true,
  ): Promise<void>[] {
    const id = entry.target.environmentId
    this.resources.delete(id)
    if (remaining.length) {
      const next = entryWithRoutes(entry, remaining)
      this.entries.set(id, next)
      this.ensureSupervisor(next)
    } else {
      this.entries.delete(id)
      this.lastCloudPresence.delete(id)
      const supervisor = this.supervisors.get(id)
      this.supervisors.delete(id)
      this.states.delete(id)
      this.shellControllers.get(id)?.dispose({ forgetCache: true })
      this.shellControllers.delete(id)
      this.clearServerConfig(id, persistRemoval)
      supervisor?.dispose()
    }

    const removedRoutes = connectionRoutes(entry).filter(
      (route) => !remaining.some((kept) => kept.target === route.target),
    )
    const removedHadPinnedTls = removedRoutes.some((route) => routeTlsFingerprint(route) !== undefined)

    if (!persistRemoval) {
      if (removedHadPinnedTls) {
        void this.auth.releaseUnusedPinnedTlsProxies(this.collectActivePinnedTlsKeys()).catch(() => {})
      }
      return []
    }
    const pending: Promise<void>[] = []
    for (const { target } of removedRoutes) {
      if (target.kind === 'Ssh') {
        pending.push(desktopSshEnvironmentApi.disconnect(target.connectionId).then(() => {}, () => {}))
      }
      if (target.kind === 'Direct' || target.kind === 'Ssh') {
        pending.push(this.vault.removeDirect(target.connectionId))
      }
    }
    if (removedHadPinnedTls) {
      pending.push(
        this.auth.releaseUnusedPinnedTlsProxies(this.collectActivePinnedTlsKeys()).catch(() => {}),
      )
    }
    if (!remaining.some(route => route.target.kind === 'KivioLink')) {
      pending.push(this.vault.removeRelayToken(id))
    }
    return pending
  }

  async removeRoute(environmentId: EnvironmentId, routeId: string): Promise<void> {
    if (this.platformManagedIds.has(environmentId)) return
    const entry = this.entries.get(environmentId)
    if (!entry) return
    const routes = connectionRoutes(entry)
    const remaining = routesAfterRemoving(routes, routeId)
    if (remaining.length === routes.length) return
    if (!remaining.length) return this.removeEnvironment(environmentId)
    const cleanup = this.detachRoutes(entry, remaining)
    this.notify()
    await Promise.all([...cleanup, this.persistCatalog()])
  }

  async removeEnvironment(environmentId: EnvironmentId): Promise<void> {
    if (this.platformManagedIds.has(environmentId)) {
      throw new Error('Primary local environment cannot be removed.')
    }
    const entry = this.entries.get(environmentId)
    if (!entry) return
    if (connectionRoutes(entry).some((r) => r.target.kind === 'KivioLink')) {
      this.removedRelayIds.add(environmentId)
    }
    const cleanup = this.detachRoutes(entry, [])
    this.notify()
    await Promise.all([...cleanup, this.persistCatalog()])
  }

  async setEnvironmentEnabled(environmentId: EnvironmentId, enabled: boolean): Promise<void> {
    const entry = this.entries.get(environmentId)
    if (!entry) return
    const nextEntry: ConnectionCatalogEntry = { ...entry, enabled }
    this.entries.set(environmentId, nextEntry)
    this.ensureSupervisor(nextEntry)
    await this.persistCatalog()
    this.notify()
  }

  retryEnvironment(environmentId: EnvironmentId): void {
    this.supervisors.get(environmentId)?.retryNow()
  }

  // ---- Kivio Link Cloud Account & Auto-Adoption ----

  private discoveryPollIntervalMs(): number {
    const background = typeof document !== 'undefined' && document.hidden
    if (this.cloudEventsConnected) {
      return background
        ? CLOUD_DISCOVERY_SSE_FALLBACK_BACKGROUND_MS
        : CLOUD_DISCOVERY_SSE_FALLBACK_FOREGROUND_MS
    }
    return background
      ? CLOUD_DISCOVERY_POLL_BACKGROUND_MS
      : CLOUD_DISCOVERY_POLL_FOREGROUND_MS
  }

  private scheduleDiscoveryTimer(): void {
    clearTimeout(this.discoveryTimer)
    this.discoveryTimer = undefined
    if (
      this.disposed ||
      !this.account ||
      this.account.expired ||
      this.networkStatus === 'offline' ||
      this.discovering
    ) {
      return
    }
    this.discoveryTimer = setTimeout(this.discover, this.discoveryPollIntervalMs())
  }

  private stopCloudEventStream(resetUnsupported = false): void {
    clearTimeout(this.cloudEventsRetryTimer)
    this.cloudEventsRetryTimer = undefined
    clearTimeout(this.cloudEventsDebounceTimer)
    this.cloudEventsDebounceTimer = undefined
    this.discoveryPendingAfterInFlight = false
    if (this.cloudEventsAbort) {
      this.cloudEventsAbort.abort()
      this.cloudEventsAbort = null
    }
    this.cloudEventsConnected = false
    this.cloudEventsFailures = 0
    if (resetUnsupported) {
      this.cloudEventsUnsupported = false
    }
  }

  private scheduleCoalescedDiscovery(): void {
    if (
      this.disposed ||
      !this.account ||
      this.account.expired ||
      this.networkStatus === 'offline'
    ) {
      return
    }
    clearTimeout(this.cloudEventsDebounceTimer)
    this.cloudEventsDebounceTimer = setTimeout(() => {
      this.cloudEventsDebounceTimer = undefined
      if (
        this.disposed ||
        !this.account ||
        this.account.expired ||
        this.networkStatus === 'offline'
      ) {
        return
      }
      if (this.discovering) {
        this.discoveryPendingAfterInFlight = true
        return
      }
      this.discover()
    }, CLOUD_EVENTS_DEBOUNCE_MS)
  }

  private scheduleCloudEventsReconnect(
    generation: number,
    session: LinkCredentials,
    minDelayMs?: number,
  ): void {
    if (
      this.disposed ||
      this.cloudEventsUnsupported ||
      generation !== this.relayGeneration ||
      session !== this.cloudSession ||
      this.networkStatus === 'offline' ||
      this.account?.expired
    ) {
      return
    }
    const stepIndex = Math.min(this.cloudEventsFailures, CLOUD_EVENTS_BACKOFF_STEPS_MS.length - 1)
    const baseDelayMs = CLOUD_EVENTS_BACKOFF_STEPS_MS[stepIndex]!
    this.cloudEventsFailures += 1
    const jitteredDelayMs = Math.round(baseDelayMs * (0.8 + Math.random() * 0.4))
    const delayMs =
      minDelayMs !== undefined && Number.isFinite(minDelayMs) && minDelayMs > 0
        ? Math.max(jitteredDelayMs, Math.round(minDelayMs))
        : jitteredDelayMs
    clearTimeout(this.cloudEventsRetryTimer)
    this.cloudEventsRetryTimer = setTimeout(() => {
      this.cloudEventsRetryTimer = undefined
      if (
        this.disposed ||
        generation !== this.relayGeneration ||
        session !== this.cloudSession ||
        this.networkStatus === 'offline' ||
        this.account?.expired
      ) {
        return
      }
      this.ensureCloudEventStream()
    }, delayMs)
  }

  private ensureCloudEventStream(): void {
    if (
      this.disposed ||
      !this.account ||
      this.account.expired ||
      this.networkStatus === 'offline' ||
      this.cloudEventsUnsupported ||
      this.cloudEventsAbort !== null ||
      this.cloudEventsRetryTimer !== undefined
    ) {
      return
    }
    const generation = this.relayGeneration
    const session = this.cloudSession
    if (!session?.accessToken) return

    const abort = new AbortController()
    this.cloudEventsAbort = abort
    const isStillCurrent = () =>
      !this.disposed &&
      !abort.signal.aborted &&
      generation === this.relayGeneration &&
      session === this.cloudSession &&
      this.networkStatus !== 'offline' &&
      !this.account?.expired

    void (async () => {
      try {
        await this.withCloudAccess((accessToken) =>
          kivioLinkCloudApi.watchEnvironmentEvents(
            {
              relayUrl: session.relayUrl,
              accessToken,
              onEvent: (event) => {
                if (!isStillCurrent()) return
                if (event.type === 'connected') {
                  this.cloudEventsConnected = true
                  this.cloudEventsFailures = 0
                  this.scheduleDiscoveryTimer()
                } else if (event.type === 'directory_changed') {
                  this.scheduleCoalescedDiscovery()
                }
              },
            },
            abort.signal,
          ),
        )
        if (this.cloudEventsAbort === abort) {
          this.cloudEventsAbort = null
        }
        if (!isStillCurrent()) return
        const wasConnected = this.cloudEventsConnected
        this.cloudEventsConnected = false
        if (wasConnected) this.scheduleDiscoveryTimer()
        this.scheduleCloudEventsReconnect(generation, session)
      } catch (error) {
        if (this.cloudEventsAbort === abort) {
          this.cloudEventsAbort = null
        }
        if (!isStillCurrent()) return
        const wasConnected = this.cloudEventsConnected
        this.cloudEventsConnected = false
        if (
          error instanceof KivioLinkHttpError &&
          (error.status === 404 || error.status === 405 || error.status === 501)
        ) {
          // Legacy v0.1.0 relay without SSE endpoint: keep standard polling with zero retries.
          this.cloudEventsUnsupported = true
          if (wasConnected) this.scheduleDiscoveryTimer()
          return
        }
        if (wasConnected) this.scheduleDiscoveryTimer()
        const retryAfterMs = error instanceof KivioLinkHttpError ? error.retryAfterMs : undefined
        this.scheduleCloudEventsReconnect(generation, session, retryAfterMs)
      }
    })()
  }

  private replaceAccount(credentials: LinkCredentials | null) {
    clearTimeout(this.discoveryTimer)
    this.discoveryTimer = undefined
    this.discovering = false
    this.discoveryFailed = false
    this.stopCloudEventStream(true)
    const generation = this.relayGeneration
    this.account = credentials ? new LinkSession(credentials,
      () => generation === this.relayGeneration && !this.disposed,
      () => {
        clearTimeout(this.discoveryTimer)
        this.discoveryTimer = undefined
        this.stopCloudEventStream(false)
        this.notify()
      },
    ) : null
    if (this.account && !this.disposed && this.networkStatus !== 'offline') {
      this.ensureCloudEventStream()
    }
  }

  withCloudAccess<T>(operation: (token: string) => Promise<T>): Promise<T> {
    if (!this.account) return Promise.reject(new DOMException('Signed out', 'AbortError'))
    return this.account.authorize(operation)
  }

  private readonly discover = () => {
    if (!this.account || this.account.expired || this.disposed || this.discovering || this.networkStatus === 'offline') return
    // Keep the last complete directory on transient errors, including offline startup.
    void this.refreshCloudEnvironments().catch(() => {})
  }

  syncPrimaryLocalLabel(label: string | null | undefined): void {
    const nextLabel = label?.trim()
    if (!nextLabel || this.disposed) return
    this.auth.setClientLabel(nextLabel)
    if (!this.primaryLocalEnvironmentId) return
    const primary = this.entries.get(this.primaryLocalEnvironmentId)
    if (primary && primary.target.label !== nextLabel) {
      const updated = entryWithLabel(primary, nextLabel)
      this.entries.set(this.primaryLocalEnvironmentId, updated)
      this.supervisors.get(this.primaryLocalEnvironmentId)?.updateEntry(updated)
      this.notify()
    }
  }

  private enqueueHostBinding<T>(task: () => Promise<T>): Promise<T> {
    const run = this.hostBindingQueue.then(task, task)
    this.hostBindingQueue = run.then(
      () => {},
      () => {},
    )
    return run
  }

  reconcileLocalHostCloudBinding(options?: { readonly force?: boolean }): Promise<void> {
    if (
      this.disposed ||
      !this.isDesktopEmbeddedHost() ||
      !this.cloudSession?.accessToken ||
      this.account?.expired
    ) {
      return Promise.resolve()
    }
    const generation = this.relayGeneration
    const session = this.cloudSession
    const force = options?.force === true
    if (
      this.hostReconcileInFlight &&
      this.hostReconcileInFlight.generation === generation &&
      this.hostReconcileInFlight.session === session &&
      (!force || this.hostReconcileInFlight.forced)
    ) {
      return this.hostReconcileInFlight.promise
    }
    if (!force && Date.now() < this.hostReconcileBackoffUntil) {
      return Promise.resolve()
    }
    const run = this.enqueueHostBinding(async () => {
      if (
        this.disposed ||
        generation !== this.relayGeneration ||
        this.cloudSession !== session ||
        this.account?.expired
      ) {
        return
      }
      if (!force && Date.now() < this.hostReconcileBackoffUntil) {
        return
      }
      let hostSnap
      try {
        hostSnap = await hostKivioLinkApi.snapshot()
      } catch {
        return
      }
      if (
        this.disposed ||
        generation !== this.relayGeneration ||
        this.cloudSession !== session ||
        this.account?.expired
      ) {
        return
      }
      if (hostSnap.config.userDisabled) {
        this.hostReconcileFailures = 0
        this.hostReconcileBackoffUntil = 0
        return
      }
      const needsReconcile =
        !hostSnap.linked ||
        hostSnap.cloudUserId !== session.user.id ||
        !hostSnap.config.enabled ||
        normalizeRelayUrl(hostSnap.config.relayUrl) !== normalizeRelayUrl(session.relayUrl)
      if (!needsReconcile) {
        this.hostReconcileFailures = 0
        this.hostReconcileBackoffUntil = 0
        return
      }
      try {
        await this.withCloudAccess((token) =>
          hostKivioLinkApi.update({
            enabled: true,
            relayUrl: session.relayUrl,
            cloudToken: token,
            cloudEmail: session.user.email,
          }),
        )
        this.hostReconcileFailures = 0
        this.hostReconcileBackoffUntil = 0
        if (
          !this.disposed &&
          generation === this.relayGeneration &&
          this.cloudSession === session
        ) {
          void this.refreshCloudEnvironments().catch(() => {})
        }
      } catch (err) {
        if (generation !== this.relayGeneration || this.cloudSession !== session) return
        const msg = err instanceof Error ? err.message : String(err)
        const isMismatch =
          (err instanceof KivioLinkHttpError &&
            (err.status === 409 ||
              err.code === 'account_mismatch' ||
              err.reason === 'account_mismatch')) ||
          /409|account_mismatch/i.test(msg)
        this.hostReconcileFailures += 1
        const delayMs = isMismatch
          ? 300_000
          : Math.min(300_000, 15_000 * 2 ** (this.hostReconcileFailures - 1))
        this.hostReconcileBackoffUntil = Date.now() + delayMs
      }
    }).finally(() => {
      if (this.hostReconcileInFlight?.promise === run) {
        this.hostReconcileInFlight = null
      }
    })
    this.hostReconcileInFlight = { generation, session, forced: force, promise: run }
    return run
  }

  async setCloudSession(input: {
    readonly user: KivioLinkCloudUser
    readonly accessToken: string
    readonly refreshToken?: string
    readonly relayUrl?: string
    readonly expiresAt?: string | number | null
  }): Promise<KivioLinkCloudUser> {
    const relayUrl = (input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL).trim()
    if (this.disposed) throw new DOMException('Registry disposed', 'AbortError')
    const previous = this.cloudSession
    const generation = ++this.relayGeneration
    const accountChanged = Boolean(
      previous &&
        (previous.user.id !== input.user.id ||
          normalizeRelayUrl(previous.relayUrl) !== normalizeRelayUrl(relayUrl)),
    )
    const coldSignIn = !previous

    if (accountChanged && previous && this.isDesktopEmbeddedHost()) {
      await this.enqueueHostBinding(async () => {
        this.hostUnlinking = true
        try {
          const hostSnap = await hostKivioLinkApi.snapshot()
          if (
            !this.disposed &&
            generation === this.relayGeneration &&
            hostSnap.linked &&
            (!hostSnap.cloudUserId || hostSnap.cloudUserId === previous.user.id)
          ) {
            await hostKivioLinkApi
              .update({
                unlink: true,
                cloudToken: previous.accessToken,
                expectedCloudUserId: previous.user.id,
              })
              .catch(() => {})
          }
        } catch {
          // Offline or expired previous token must never block switching accounts.
        } finally {
          this.hostUnlinking = false
        }
      })
      if (this.disposed || generation !== this.relayGeneration) {
        throw new DOMException('Account changed', 'AbortError')
      }
    }

    let cleanup: Promise<void>[] = []
    if (accountChanged) {
      cleanup = this.detachCloud()
    } else if (coldSignIn && this.removedRelayIds.size > 0) {
      this.removedRelayIds.clear()
      cleanup.push(this.persistCatalog())
    }

    const next = {
      user: input.user,
      loginId: crypto.randomUUID(),
      accessToken: input.accessToken,
      refreshToken: input.refreshToken,
      relayUrl,
      expiresAt: input.expiresAt ?? null,
    }
    await Promise.all([
      ...cleanup,
      this.writeCloud(() => clientPrivateStoreWrite('cloud_session', JSON.stringify(next))),
    ])
    if (generation !== this.relayGeneration) throw new DOMException('Account changed', 'AbortError')
    this.hostReconcileFailures = 0
    this.hostReconcileBackoffUntil = 0
    this.replaceAccount(next)
    this.notify()
    this.broadcastWakeup('credentials-changed')
    try {
      await this.refreshCloudEnvironments()
    } catch {
      // Transient discovery errors set cloudStatus = 'unavailable' and retry on the 15s timer
      // without surfacing a false sign-in failure after cloud_session has already succeeded.
    }
    if (this.disposed || generation !== this.relayGeneration) {
      throw new DOMException('Account changed', 'AbortError')
    }
    await this.reconcileLocalHostCloudBinding({ force: true })
    return input.user
  }

  async switchLocalHostToCurrentAccount(): Promise<KivioLinkHostSnapshot | null> {
    if (
      this.disposed ||
      !this.isDesktopEmbeddedHost() ||
      !this.cloudSession ||
      this.account?.expired
    ) {
      return null
    }
    const generation = this.relayGeneration
    const session = this.cloudSession
    const updated = await this.enqueueHostBinding(async () => {
      if (
        this.disposed ||
        generation !== this.relayGeneration ||
        this.cloudSession !== session ||
        this.account?.expired
      ) {
        return null
      }
      this.hostUnlinking = true
      try {
        await hostKivioLinkApi.update({ unlink: true, cloudToken: null })
        if (
          this.disposed ||
          generation !== this.relayGeneration ||
          this.cloudSession !== session ||
          this.account?.expired
        ) {
          return null
        }
        const nextSnap = await this.withCloudAccess((token) =>
          hostKivioLinkApi.update({
            enabled: true,
            relayUrl: session.relayUrl,
            cloudToken: token,
            cloudEmail: session.user.email,
          }),
        )
        this.hostReconcileFailures = 0
        this.hostReconcileBackoffUntil = 0
        return nextSnap
      } finally {
        this.hostUnlinking = false
      }
    })
    if (updated && !this.disposed && generation === this.relayGeneration && this.cloudSession === session) {
      await this.refreshCloudEnvironments().catch(() => {})
    }
    return updated
  }

  async signInKivioLink(input: {
    readonly email: string
    readonly password: string
    readonly displayName?: string
    readonly register?: boolean
    readonly relayUrl?: string
  }, signal?: AbortSignal): Promise<KivioLinkCloudUser> {
    const relayUrl = (input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL).trim()
    const generation = this.relayGeneration
    const authRes = input.register
      ? await kivioLinkCloudApi.register({
          relayUrl,
          email: input.email,
          password: input.password,
          displayName: input.displayName,
        }, signal)
      : await kivioLinkCloudApi.login({
          relayUrl,
          email: input.email,
          password: input.password,
        }, signal)

    if (signal?.aborted || generation !== this.relayGeneration) throw new DOMException('Account changed', 'AbortError')
    if (!authRes.user.id || !authRes.accessToken) throw new Error('Invalid Kivio Link session')
    return this.setCloudSession({
      user: authRes.user,
      accessToken: authRes.accessToken,
      ...(authRes.refreshToken ? { refreshToken: authRes.refreshToken } : {}),
      relayUrl,
      expiresAt: authRes.expiresAt,
    })
  }

  private detachCloud(): Promise<void>[] {
    this.replaceAccount(null)
    this.cloudEnvironments = []
    this.lastCloudPresence.clear()
    this.removedRelayIds.clear()
    this.hostReconcileFailures = 0
    this.hostReconcileBackoffUntil = 0
    const cleanup: Promise<void>[] = []
    const removedKivioLinkIds: EnvironmentId[] = []
    for (const [id, entry] of this.entries) {
      if (this.platformManagedIds.has(id)) continue
      const routes = connectionRoutes(entry)
      const remaining = routesAfterSignOut(routes)
      if (remaining.length !== routes.length) {
        removedKivioLinkIds.push(id)
        cleanup.push(...this.detachRoutes(entry, remaining))
      }
    }
    for (const hook of globalCloudAccountResetHooks) {
      try {
        hook()
      } catch {
        // Never allow a subscriber error to interrupt account detach
      }
    }
    for (const listener of this.cloudAccountChangeListeners) {
      try {
        listener({ removedEnvironmentIds: removedKivioLinkIds })
      } catch {
        // Never allow a subscriber error to interrupt account detach
      }
    }
    if (this.isDesktopEmbeddedHost() && removedKivioLinkIds.length > 0) {
      for (const envId of removedKivioLinkIds) {
        cleanup.push(
          invokeEmbedded(this, 'kivio_peer_settings', {
            action: { action: 'unlink', environment_id: envId },
          })
            .then(() => {})
            .catch(() => {}),
        )
      }
    }
    this.notify()
    cleanup.push(this.persistCatalog())
    return cleanup
  }

  async signOutKivioLink(): Promise<void> {
    const previous = this.cloudSession
    this.relayGeneration++
    const hostUnlinkTask =
      previous && this.isDesktopEmbeddedHost()
        ? this.enqueueHostBinding(async () => {
            this.hostUnlinking = true
            try {
              const hostSnap = await hostKivioLinkApi.snapshot()
              if (
                hostSnap.linked &&
                (!hostSnap.cloudUserId || hostSnap.cloudUserId === previous.user.id)
              ) {
                await hostKivioLinkApi
                  .update({
                    unlink: true,
                    cloudToken: previous.accessToken,
                    expectedCloudUserId: previous.user.id,
                  })
                  .catch(() => {})
              }
            } catch {
              // Best-effort local host unlink on sign-out
            } finally {
              this.hostUnlinking = false
            }
          })
        : Promise.resolve()
    const cleanup = this.detachCloud()
    this.broadcastWakeup('credentials-changed')
    await Promise.all([
      hostUnlinkTask,
      ...cleanup,
      this.writeCloud(() => clientPrivateStoreWrite('cloud_session', null)),
    ])
  }

  /** End this browser's Remote Web sessions. Local removal and server
   * revocation have separate outcomes when a host is offline. */
  async signOutRemoteWeb(): Promise<{ unconfirmed: boolean }> {
    if (safeIsTauriRuntime() || this.platformManagedIds.size) {
      throw new Error('Remote Web sign-out is unavailable on desktop')
    }
    this.relayGeneration++
    const results = await Promise.allSettled([...this.entries].map(async ([id, entry]) => {
      const session = this.supervisors.get(id)?.getSession()
      if (!session || session.prepared.environmentId !== id) return false
      const response = await session.fetchAuthorized('/api/v1/auth/logout', {
        method: 'POST',
        credentials: 'omit',
        headers: { 'X-Remote-Client': '1' },
        signal: AbortSignal.timeout(5000),
        surviveSessionClose: true,
      })
      // Alternate independently paired endpoints can carry separate grants.
      const saved = connectionRoutes(entry).filter(route =>
        route.profile?.kind !== 'DirectProfile' || !route.profile.learned)
      return response.ok && saved.length <= 1
    }))
    this.dispose(true)
    // Remove the documents rather than serializing an empty object. This
    // also works when localStorage is full and signals other tabs to exit.
    const clearCredentials = () => clientPrivateStoreWrite('credentials', null)
    await Promise.all([
      this.writeCloud(() => clientPrivateStoreWrite('cloud_session', null)),
      this.writeCatalog(() => clientPrivateStoreWrite('catalog', null)),
      typeof navigator !== 'undefined' && navigator.locks
        ? navigator.locks.request('kivio:credentials', clearCredentials)
        : clearCredentials(),
    ])
    return { unconfirmed: results.some(result => result.status === 'rejected' || !result.value) }
  }

  async refreshCloudEnvironments(): Promise<ReadonlyArray<KivioLinkCloudEnvironment>> {
    const session = this.cloudSession
    if (!session?.accessToken) return []
    const refresh = ++this.cloudRefresh
    const generation = this.relayGeneration
    const current = () =>
      generation === this.relayGeneration && session === this.cloudSession && refresh === this.cloudRefresh
    clearTimeout(this.discoveryTimer)
    this.discoveryTimer = undefined
    this.discovering = true
    this.discoveryPendingAfterInFlight = false
    let listed
    try {
      listed = await this.withCloudAccess(accessToken => kivioLinkCloudApi.listEnvironments({
        relayUrl: session.relayUrl, accessToken,
      }, AbortSignal.timeout(15_000)))
      if (current()) this.discoveryFailed = false
    } catch (error) {
      if (!current()) return []
      this.discoveryFailed = true
      this.notify()
      throw error
    } finally {
      if (current()) {
        this.discovering = false
        if (this.discoveryPendingAfterInFlight) {
          this.discoveryPendingAfterInFlight = false
          if (this.networkStatus !== 'offline' && !this.account?.expired && !this.disposed) {
            queueMicrotask(this.discover)
          }
        } else {
          this.scheduleDiscoveryTimer()
        }
      }
    }
    if (!current()) return []
    this.cloudEnvironments = listed

    let changed = false
    const registered = new Set(listed.map(env => env.environmentId))
    const cleanup: Promise<void>[] = []
    // The server includes offline hosts. Only a successful full response can
    // retire a registration. Keep direct credentials provisioned independently.
    for (const [id, entry] of this.entries) {
      if (registered.has(id) || this.platformManagedIds.has(id)) continue
      const routes = connectionRoutes(entry)
      const remaining = routesAfterSignOut(routes)
      if (remaining.length === routes.length) continue
      cleanup.push(...this.detachRoutes(entry, remaining))
      changed = true
    }
    for (const id of [...this.lastCloudPresence.keys()]) {
      if (!registered.has(id)) this.lastCloudPresence.delete(id)
    }
    for (const cloudEnv of listed) {
      if (this.platformManagedIds.has(cloudEnv.environmentId)) continue
      if (this.removedRelayIds.has(cloudEnv.environmentId)) continue
      const prevPresence = this.lastCloudPresence.get(cloudEnv.environmentId)
      const endpointUrl = cloudEnv.endpoint?.httpBaseUrl
      const envGeneration = cloudEnv.generation ?? null
      this.lastCloudPresence.set(cloudEnv.environmentId, {
        status: cloudEnv.status,
        generation: envGeneration,
        endpointUrl,
      })
      if (this.entries.has(cloudEnv.environmentId)) {
        const existing = this.entries.get(cloudEnv.environmentId)!
        const supervisor = this.supervisors.get(cloudEnv.environmentId)
        const presenceAdvanced =
          cloudEnv.status === 'online' &&
          (prevPresence?.status !== 'online' ||
            (envGeneration != null &&
              prevPresence?.generation != null &&
              envGeneration !== prevPresence.generation) ||
            (Boolean(endpointUrl) &&
              Boolean(prevPresence?.endpointUrl) &&
              endpointUrl !== prevPresence.endpointUrl))
        const supState = supervisor?.getState()
        const canWake =
          supState?.phase === 'backoff' ||
          (supState?.phase === 'blocked' &&
            supState.lastFailure?._tag === 'ConnectionBlockedError' &&
            supState.lastFailure.failureCause === 'not_linked')
        if (
          existing.enabled &&
          presenceAdvanced &&
          canWake &&
          connectionRoutes(existing).some(r => r.target.kind === 'KivioLink')
        ) {
          supervisor?.retryNow()
        }
        const machine = cloudEnv.descriptor?.platform?.machine || existing.machine
        const alwaysOn = cloudEnv.descriptor?.alwaysOn === undefined
          ? existing.alwaysOn : cloudEnv.descriptor.alwaysOn ?? undefined
        const nextLabel =
          hasKivioLinkRoute(existing) && cloudEnv.label?.trim()
            ? cloudEnv.label.trim()
            : existing.target.label
        if (
          existing.alwaysOn !== alwaysOn ||
          existing.machine !== machine ||
          existing.target.label !== nextLabel
        ) {
          const updated = { ...entryWithLabel(existing, nextLabel), machine, alwaysOn }
          this.entries.set(cloudEnv.environmentId, updated)
          supervisor?.updateEntry(updated)
          changed = true
        }
        continue
      }
      if (this.adoptCloudEnvironmentFromMemory(cloudEnv)) {
        changed = true
      }
    }

    this.notify()
    if (changed) await Promise.all([...cleanup, this.persistCatalog()])
    return current() ? listed : []
  }

  private adoptCloudEnvironmentFromMemory(cloudEnv: KivioLinkCloudEnvironment): boolean {
    if (this.platformManagedIds.has(cloudEnv.environmentId) || this.entries.has(cloudEnv.environmentId)) {
      return false
    }
    const adopted: ConnectionCatalogEntry = {
      target: {
        kind: 'KivioLink',
        environmentId: cloudEnv.environmentId,
        label: cloudEnv.label || cloudEnv.environmentId,
      },
      profile: null,
      enabled: true,
      machine: cloudEnv.descriptor?.platform?.machine ?? undefined,
      alwaysOn: cloudEnv.descriptor?.alwaysOn ?? undefined,
    }
    this.entries.set(cloudEnv.environmentId, adopted)
    this.ensureSupervisor(adopted)
    return true
  }

  async adoptRemovedCloudEnvironment(environmentId: EnvironmentId): Promise<void> {
    const wasRemoved = this.removedRelayIds.delete(environmentId)
    const cached = this.cloudEnvironments.find((env) => env.environmentId === environmentId)
    let changed = wasRemoved
    if (cached && this.adoptCloudEnvironmentFromMemory(cached)) {
      changed = true
    }
    if (changed) {
      await this.persistCatalog()
    }
    this.notify()
    await this.refreshCloudEnvironments().catch(() => {})
  }

  async adoptAllRemovedCloudEnvironments(): Promise<void> {
    if (this.removedRelayIds.size === 0) return
    const restoredIds = new Set(this.removedRelayIds)
    this.removedRelayIds.clear()
    for (const env of this.cloudEnvironments) {
      if (restoredIds.has(env.environmentId)) {
        this.adoptCloudEnvironmentFromMemory(env)
      }
    }
    await this.persistCatalog()
    this.notify()
    await this.refreshCloudEnvironments().catch(() => {})
  }

  async addCloudRoute(environmentId: EnvironmentId): Promise<void> {
    const entry = this.entries.get(environmentId)
    if (!this.cloudSession || !this.cloudEnvironments.some(env => env.environmentId === environmentId) ||
      !entry || this.platformManagedIds.has(environmentId)) {
      throw new Error('Kivio Link device unavailable')
    }
    if (hasKivioLinkRoute(entry)) return
    const next = entryWithRoutes(entry, [...connectionRoutes(entry), {
      target: { kind: 'KivioLink', environmentId, label: entry.target.label },
      profile: null,
    }])
    this.removedRelayIds.delete(environmentId)
    this.entries.set(environmentId, next)
    const supervisor = this.ensureSupervisor(next)
    if (entry.enabled && !supervisor.getSession()) supervisor.retryNow()
    this.notify()
    await this.persistCatalog()
  }

  getCloudAccessToken(): string | null {
    return this.account?.expired ? null : this.cloudSession?.accessToken ?? null
  }

  // ---- Scoped Remote Environment Settings CAS (Strict No-Fallback Guarantee) ----

  /**
   * Reads settings for a specific `environmentId`.
   * NEVER falls back to `PrimaryLocal` when a remote environment is offline!
   */
  async readEnvironmentSettings(environmentId: EnvironmentId): Promise<SettingsSnapshot> {
    const entry = this.entries.get(environmentId)
    if (!entry) {
      throw new Error(`Environment ${environmentId} is not registered.`)
    }
    if (this.isEmbeddedPrimaryLocal(environmentId)) {
      return normalizeSettingsSnapshot(await invokeEmbedded<SettingsSnapshot>(this, 'get_settings'))
    }
    const session = this.supervisors.get(environmentId)?.getSession()
    if (!session) {
      throw new Error(
        `Environment "${entry.target.label}" is currently offline. Settings cannot be read or redirected to another machine.`,
      )
    }
    const snapshot = await session.invokeRpc<SettingsSnapshot>('get_settings')
    if (this.supervisors.get(environmentId)?.getSession() !== session) {
      throw new DOMException('Environment connection changed', 'AbortError')
    }
    return snapshot
  }

  /**
   * Saves settings for a specific `environmentId` using `{ epoch, revision }` CAS.
   * NEVER falls back to `PrimaryLocal` when a remote environment is offline!
   */
  async saveEnvironmentSettings(
    environmentId: EnvironmentId,
    settings: Settings,
    expectedVersion: SettingsVersion,
  ): Promise<SettingsSnapshot> {
    const entry = this.entries.get(environmentId)
    if (!entry) {
      throw new Error(`Environment ${environmentId} is not registered.`)
    }
    if (this.isEmbeddedPrimaryLocal(environmentId)) {
      return normalizeSettingsSnapshot(await invokeEmbedded<SettingsSnapshot>(this, 'save_settings', { settings, expectedVersion }))
    }
    const session = this.supervisors.get(environmentId)?.getSession()
    if (!session) {
      throw new Error(
        `Environment "${entry.target.label}" is offline. Refusing to write settings to local host.`,
      )
    }
    const saved = await session.invokeRpc<SettingsSnapshot>('save_settings', {
      settings,
      expectedVersion,
    })
    if (this.supervisors.get(environmentId)?.getSession() !== session) {
      throw new DOMException('Environment connection changed', 'AbortError')
    }
    return saved
  }

  dispose(forgetCache = false): void {
    if (this.disposed) return
    this.disposed = true
    this.relayGeneration++
    this.replaceAccount(null)
    void this.auth.releaseAllPinnedTlsProxies().catch(() => {})
    this.cloudEnvironments = []
    this.lastCloudPresence.clear()
    this.entries.clear()
    this.resources.clear()
    if (forgetCache) {
      for (const envId of this.serverConfigs.keys()) {
        void this.envCache.removeServerConfig(envId).catch(() => {})
      }
    }
    this.serverConfigs.clear()
    this.serverConfigGeneration.clear()
    this.serverConfigHydrations.clear()
    this.snapshotCache = null
    if (typeof window !== 'undefined') {
      window.removeEventListener('online', this.onNetworkChange)
      window.removeEventListener('focus', this.onVisibilityChange)
      window.removeEventListener('pageshow', this.onVisibilityChange)
      window.removeEventListener('offline', this.onNetworkChange)
      window.removeEventListener('storage', this.onBrowserStorage)
      document.removeEventListener('visibilitychange', this.onVisibilityChange)
    }
    for (const shellCtrl of this.shellControllers.values()) {
      shellCtrl.dispose({ forgetCache })
    }
    this.shellControllers.clear()
    for (const sup of this.supervisors.values()) {
      sup.dispose()
    }
    this.supervisors.clear()
    this.states.clear()
    this.listeners.clear()
    this.browserSignOutListeners.clear()
    this.cloudAccountChangeListeners.clear()
    this.unsubHostKivioLink?.()
    this.unsubHostKivioLink = undefined
  }
}

let sharedRegistry: EnvironmentRegistry | null = null

export function getSharedEnvironmentRegistry(): EnvironmentRegistry {
  if (!sharedRegistry) {
    sharedRegistry = new EnvironmentRegistry()
  }
  return sharedRegistry
}

export function resetSharedEnvironmentRegistryForTest(): void {
  sharedRegistry?.dispose()
  sharedRegistry = null
}
