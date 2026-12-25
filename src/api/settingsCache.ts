import {
  api,
  isSettingsVersionConflict,
  type Settings,
  type SettingsChangedEvent,
  type SettingsSnapshot,
  type SettingsVersion,
} from './tauri'
import {
  browserPreferencesKey, clientPreferences, clientStore, sameVersion, settingsConflict, withPreferences,
  type ClientSnapshot, type ViewVersion,
} from './clientPreferences'
import {
  environmentReadScope,
  environmentView,
  requireCurrentView,
  subscribeReadScope,
} from './environmentView'

/**
 * Keep canonical host settings separate from the client-facing projection.
 *
 * Settings and their version are deliberately inseparable here. Full writes
 * must provide the version the edited value was read from; this module never
 * borrows a newer cache version to endorse an older full Settings object.
 */
let host: SettingsSnapshot | null = null
let client: ClientSnapshot | null = null
let lastClientSnapshot: ClientSnapshot | null = null
let cached: SettingsSnapshot | null = null
let inflight: Promise<SettingsSnapshot> | null = null
let nextRequestSequence = 0
let lastAcceptedRequestSequence = 0
let firstViewRequestSequence = 0
let firstReadScopeRequestSequence = 0
let lastViewRevision = environmentView().revision
const MAX_SESSION_SETTINGS_CACHE = 8
const sessionHostSnapshots = new Map<number, SettingsSnapshot>()

function rememberSessionHostSnapshot(session: number, snapshot: SettingsSnapshot): void {
  if (session <= 0) return
  sessionHostSnapshots.delete(session)
  sessionHostSnapshots.set(session, snapshot)
  if (sessionHostSnapshots.size > MAX_SESSION_SETTINGS_CACHE) {
    sessionHostSnapshots.delete(sessionHostSnapshots.keys().next().value!)
  }
}

subscribeReadScope(() => {
  const currentViewRevision = environmentView().revision
  if (currentViewRevision !== lastViewRevision) {
    lastViewRevision = currentViewRevision
    inflight = null
    firstViewRequestSequence = nextRequestSequence + 1
    firstReadScopeRequestSequence = nextRequestSequence + 1
    const nextSession = environmentReadScope()
    const rememberedHost = nextSession > 0 ? sessionHostSnapshots.get(nextSession) ?? null : null
    const store = clientStore()
    if (rememberedHost && (!store || lastClientSnapshot)) {
      host = rememberedHost
      client = store ? lastClientSnapshot : null
      if (client) {
        const version: ViewVersion = {
          ...host.version,
          client: client.version,
          viewRevision: currentViewRevision,
        }
        cached = { settings: withPreferences(host.settings, client.preferences), version }
      } else {
        cached = host
      }
      notifySettingsUpdated(cached)
      void refreshSettingsSnapshot().catch(() => {})
      return
    }
    host = null
    client = null
    cached = null
    return
  }
  // Same-environment reconnect or route upgrade: keep host/client/cached and
  // firstViewRequestSequence intact so active editors and in-flight two-phase saves
  // do not hit false versionConflict or split writes; reject only stale reads from
  // the retired connection and reconcile in the background when a live session attaches.
  inflight = null
  firstReadScopeRequestSequence = nextRequestSequence + 1
  if (cached && environmentReadScope() > 0) {
    void refreshSettingsSnapshot().catch(() => {})
  }
})

type SettingsListener = (settings: Settings) => void
type SettingsSnapshotListener = (snapshot: SettingsSnapshot) => void
const listeners = new Set<SettingsListener>()
const snapshotListeners = new Set<SettingsSnapshotListener>()

function isEventAhead(event: SettingsChangedEvent): boolean {
  if (!cached) return true
  if (event.version.epoch !== cached.version.epoch) return true
  return event.version.revision > cached.version.revision
}

function notifySettingsUpdated(snapshot: SettingsSnapshot): void {
  for (const listener of [...snapshotListeners]) {
    try {
      listener(snapshot)
    } catch (error) {
      console.error('[settingsCache] snapshot listener failed', error)
    }
  }
  for (const listener of [...listeners]) {
    try {
      listener(snapshot.settings)
    } catch (error) {
      console.error('[settingsCache] listener failed', error)
    }
  }
}

/**
 * Accept only monotonic snapshots. Revisions are comparable within an epoch.
 * Across backend restarts, request order prevents an old in-flight response
 * from replacing a snapshot fetched from the new process.
 */
function acceptSnapshot(
  incoming: SettingsSnapshot,
  requestSequence: number,
  notify: boolean,
  local?: ClientSnapshot,
  isRead = false,
): SettingsSnapshot {
  const minSequence = isRead
    ? Math.max(firstViewRequestSequence, firstReadScopeRequestSequence)
    : firstViewRequestSequence
  if (requestSequence < minSequence) {
    throw new DOMException('Settings target changed', 'AbortError')
  }
  const newer = (next: SettingsVersion, current?: SettingsVersion) => !current ||
    (next.epoch === current.epoch ? next.revision > current.revision : requestSequence >= lastAcceptedRequestSequence)
  const changedHost = newer(incoming.version, host?.version)
  const changedClient = local && newer(local.version, client?.version)
  if (changedHost || !host) host = incoming
  rememberSessionHostSnapshot(environmentReadScope(), host)
  if (changedClient) {
    client = local
    lastClientSnapshot = local
  }
  if (sameVersion(host.version, incoming.version)) {
    lastAcceptedRequestSequence = Math.max(lastAcceptedRequestSequence, requestSequence)
  }
  if (!cached || changedHost || changedClient) {
    if (client) {
      const version: ViewVersion = { ...host.version, client: client.version, viewRevision: environmentView().revision }
      cached = { settings: withPreferences(host.settings, client.preferences), version }
    } else cached = host
    if (notify) notifySettingsUpdated(cached)
  }
  return cached
}

async function readSnapshot(requestSequence: number, notify: boolean) {
  const [snapshot, local] = await Promise.all([api.getSettings(), clientStore()?.read()])
  return acceptSnapshot(snapshot, requestSequence, notify, local, true)
}

// The window can paint immediately, even if a remote conversation is offline.
export async function getWindowPreferences() {
  const store = clientStore()
  if (!store) return getSettingsCached()
  return client?.preferences ?? (await store.read()).preferences
}

function requireHostVersion(version: ViewVersion): SettingsVersion {
  if (version.viewRevision !== undefined && version.viewRevision !== environmentView().revision) {
    throw new DOMException('Settings target changed', 'AbortError')
  }
  if (!clientStore()) {
    if (version.client) throw new DOMException('Settings target changed', 'AbortError')
    return version
  }
  if (!version.client || !host || !client || !sameVersion(version, host.version) ||
      !sameVersion(version.client, client.version)) {
    throw settingsConflict(version, cached?.version ?? version)
  }
  return host.version
}

function beginRequest(): number {
  nextRequestSequence += 1
  return nextRequestSequence
}

/** Subscribe to Settings-only compatibility updates. */
export function subscribeSettings(listener: SettingsListener): () => void {
  listeners.add(listener)
  return () => { listeners.delete(listener) }
}

/** Subscribe to canonical values together with their exact backend version. */
export function subscribeSettingsSnapshot(listener: SettingsSnapshotListener): () => void {
  snapshotListeners.add(listener)
  return () => { snapshotListeners.delete(listener) }
}

export function peekSettingsSnapshot(): SettingsSnapshot | null {
  return cached
}

/** Settings-only compatibility view. Treat the returned object as read-only. */
export function peekSettings(): Settings | null {
  return cached?.settings ?? null
}

/** Cached snapshot read; concurrent cold reads share one IPC request. */
export function getSettingsSnapshotCached(): Promise<SettingsSnapshot> {
  if (cached) return Promise.resolve(cached)
  if (inflight) return inflight
  return startSnapshotRead(false)
}

// A navigation refresh can also satisfy the first mounted readers. Explicit
// refreshes always start a new read, even if an older request is outstanding.
function startSnapshotRead(notify: boolean) {
  const request = readSnapshot(beginRequest(), notify)
    .finally(() => {
      if (inflight === request) inflight = null
    })
  inflight = request
  return request
}

export async function getSettingsCached(): Promise<Settings> {
  return (await getSettingsSnapshotCached()).settings
}

/** Force an authoritative read. Failure leaves the previous cache intact. */
export function refreshSettingsSnapshot(): Promise<SettingsSnapshot> {
  return startSnapshotRead(true)
}

export async function refreshSettings(): Promise<Settings> {
  return (await refreshSettingsSnapshot()).settings
}

/**
 * Subscribe once per webview. Versioned events carry no settings or secrets;
 * an ahead event triggers an authoritative read. Focus/visibility refreshes
 * recover from a notification missed while a window was suspended.
 */
export async function startBackendSettingsSync(): Promise<() => void> {
  let stopped = false
  const refresh = () => {
    if (stopped) return
    void refreshSettingsSnapshot().catch((error) => {
      console.error('[settingsCache] backend refresh failed', error)
    })
  }
  const unlisten = await api.onKivioSettingsChanged((event) => {
    if (!stopped && isEventAhead(event)) refresh()
  })
  const onStorage = (event: StorageEvent) => {
    if (event.key === browserPreferencesKey) refresh()
  }
  const onFocus = () => refresh()
  const onVisibilityChange = () => {
    if (typeof document === 'undefined' || document.visibilityState === 'visible') refresh()
  }
  if (typeof window !== 'undefined') {
    window.addEventListener('focus', onFocus)
    window.addEventListener('storage', onStorage)
  }
  if (typeof document !== 'undefined') document.addEventListener('visibilitychange', onVisibilityChange)
  return () => {
    stopped = true
    unlisten()
    if (typeof window !== 'undefined') {
      window.removeEventListener('focus', onFocus)
      window.removeEventListener('storage', onStorage)
    }
    if (typeof document !== 'undefined') document.removeEventListener('visibilitychange', onVisibilityChange)
  }
}

/** Commit a full object against the exact version from which it was edited. */
export async function saveSettingsSnapshotCached(
  settings: Settings,
  expectedVersion: SettingsVersion,
): Promise<SettingsSnapshot> {
  const requestSequence = beginRequest()
  const hostVersion = requireHostVersion(expectedVersion)
  const store = clientStore()
  if (!store) {
    const saved = await api.saveSettings(settings, hostVersion)
    return acceptSnapshot(saved, requestSequence, true)
  }

  if (!host || !client || !cached) throw new DOMException('Settings unavailable', 'AbortError')
  const view = environmentView()
  const base = host
  const local = client
  const preferences = clientPreferences(settings)
  // Restore the host's own appearance and profile before any full-object RPC.
  const execution = withPreferences(settings, clientPreferences(base.settings))
  let saved = base
  if (JSON.stringify(execution) !== JSON.stringify(base.settings)) {
    saved = await api.saveSettings(execution, hostVersion)
    requireCurrentView(view)
    acceptSnapshot(saved, requestSequence, true)
  }
  if (JSON.stringify(preferences) === JSON.stringify(local.preferences)) return cached
  const updated = await store.save(preferences, local.version)
  return acceptSnapshot(saved, requestSequence, true, updated)
}

/** Settings-only compatibility result; expectedVersion remains mandatory. */
export async function saveSettingsCached(
  settings: Settings,
  expectedVersion: SettingsVersion,
): Promise<Settings> {
  return (await saveSettingsSnapshotCached(settings, expectedVersion)).settings
}

/** Import is a full replacement and therefore validates the version captured
 * before the file-picking/import operation started. */
export async function importSettingsSnapshotCached(
  path: string,
  expectedVersion: SettingsVersion,
  trusted?: boolean,
): Promise<SettingsSnapshot> {
  const requestSequence = beginRequest()
  const version = requireHostVersion(expectedVersion)
  const imported = trusted ? await api.importSettings(path, version, true) : await api.importSettings(path, version)
  return acceptSnapshot(imported, requestSequence, true)
}

export async function importSettingsCached(
  path: string,
  expectedVersion: SettingsVersion,
): Promise<Settings> {
  return (await importSettingsSnapshotCached(path, expectedVersion)).settings
}

export type UpdateSettingsCachedOptions = {
  /** Number of fresh-read/reapply attempts after the initial CAS conflict. */
  maxConflictRetries?: number
}

/**
 * Safely perform a narrow read-modify-write operation. `mutate` must be pure:
 * on a version conflict it is re-run against one fresh canonical snapshot.
 * Long-lived editors must use their own three-way merge controller instead.
 */
export async function updateSettingsCached(
  mutate: (current: Settings) => Settings,
  options: UpdateSettingsCachedOptions = {},
): Promise<Settings> {
  const view = environmentView()
  const maxConflictRetries = Math.max(0, options.maxConflictRetries ?? 1)
  let base = await refreshSettingsSnapshot()
  for (let conflicts = 0; conflicts <= maxConflictRetries; conflicts += 1) {
    requireCurrentView(view)
    const next = mutate(base.settings)
    try {
      return await saveSettingsCached(next, base.version)
    } catch (error) {
      requireCurrentView(view)
      if (!isSettingsVersionConflict(error) || conflicts >= maxConflictRetries) throw error
      base = await refreshSettingsSnapshot()
    }
  }
  throw new Error('unreachable settings update state')
}

/** Lightweight backend mutations return the new canonical snapshot/version. */
export async function setFavoriteModelsCached(models: string[]): Promise<void> {
  const requestSequence = beginRequest()
  const [saved, local] = await Promise.all([api.setFavoriteModels(models), client ? undefined : clientStore()?.read()])
  acceptSnapshot(saved, requestSequence, true, local)
}

export async function markReleaseHighlightsSeenCached(ids: string[]): Promise<void> {
  const cleaned = ids.map((id) => id.trim()).filter(Boolean)
  if (cleaned.length === 0) return
  if (clientStore()) {
    await updateSettingsCached(current => ({
      ...current, seenReleaseHighlights: [...new Set([...(current.seenReleaseHighlights ?? []), ...cleaned])],
    }))
    return
  }
  const requestSequence = beginRequest()
  const saved = await api.markReleaseHighlightsSeen(cleaned)
  acceptSnapshot(saved, requestSequence, true)
}

export async function setTranslateCardSizeCached(width: number): Promise<void> {
  const requestSequence = beginRequest()
  const [saved, local] = await Promise.all([api.setTranslateCardSize(width), client ? undefined : clientStore()?.read()])
  acceptSnapshot(saved, requestSequence, true, local)
}

/** Test-only reset. */
export function __resetSettingsCacheForTest(): void {
  host = null
  client = null
  lastClientSnapshot = null
  cached = null
  inflight = null
  sessionHostSnapshots.clear()
  firstViewRequestSequence = 0
  firstReadScopeRequestSequence = 0
  lastViewRevision = environmentView().revision
  nextRequestSequence = 0
  lastAcceptedRequestSequence = 0
  listeners.clear()
  snapshotListeners.clear()
}
