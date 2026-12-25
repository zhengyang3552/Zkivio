// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import * as contracts from '../api/environmentContracts'
import type { SettingsSnapshot } from '../api/tauri'
import type { ConnectionDriver } from './driver'
import type { ConnectionRoute } from './model'
import { EnvironmentRegistry } from './registry'
import { connectionRoutes } from './routes'
import type { EnvironmentRpcSession } from './session'
import { normalizeShellSnapshot } from './shellReducer'
import { createBrowserShellCacheStorage } from './shellState'

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((done) => { resolve = done })
  return { promise, resolve }
}

const account = (id: string) => ({ user: { id, email: id + '@example.org' }, accessToken: 'test-' + id })
const host = (environmentId: string): contracts.KivioLinkCloudEnvironment =>
  ({ environmentId, label: environmentId, status: 'online' })
const direct = (connectionId: string, pairedOver?: 'kivio-link'): ConnectionRoute => ({
  target: { kind: 'Direct', connectionId, environmentId: 'mac', label: 'Mac' },
  profile: {
    kind: 'DirectProfile', connectionId, environmentId: 'mac', label: 'Mac',
    httpBaseUrl: 'https://mac.example.org', wsBaseUrl: 'wss://mac.example.org', pairedOver,
  },
})

describe('Environment registry lifetime', () => {
  const store = new Map<string, string>()
  let registry: EnvironmentRegistry

  beforeEach(() => {
    store.clear()
    vi.spyOn(contracts, 'clientPrivateStoreRead').mockImplementation(async key => store.get(key) ?? null)
    vi.spyOn(contracts, 'clientPrivateStoreWrite').mockImplementation(async (key, value) => {
      if (value === null) store.delete(key)
      else store.set(key, value)
    })
    vi.spyOn(contracts.kivioLinkCloudApi, 'listEnvironments').mockResolvedValue([host('mac')])
    const driver: ConnectionDriver = {
      connect: () => new Promise(() => {}),
      checkHost: async () => 'silent',
      preflight: async () => 'silent',
    }
    registry = new EnvironmentRegistry({ driver })
  })

  afterEach(() => {
    registry.dispose()
    sessionStorage.removeItem('kivio:active-environment')
    localStorage.removeItem('kivio:shell-cache:mac')
    vi.restoreAllMocks()
  })

  it('coalesces window restore signals and probes a focused desktop even without visibilitychange', async () => {
    vi.useFakeTimers()
    try {
      await registry.start()
      const wakeup = vi.spyOn(registry, 'broadcastWakeup')
      window.dispatchEvent(new Event('focus'))
      window.dispatchEvent(new Event('pageshow'))
      document.dispatchEvent(new Event('visibilitychange'))
      expect(wakeup.mock.calls).toEqual([['application-active-probe']])
      await vi.advanceTimersByTimeAsync(5_000)
      window.dispatchEvent(new Event('focus'))
      expect(wakeup).toHaveBeenCalledTimes(2)
      registry.dispose()
      await vi.advanceTimersByTimeAsync(5_000)
      window.dispatchEvent(new Event('pageshow'))
      expect(wakeup).toHaveBeenCalledTimes(2)
    } finally {
      vi.useRealTimers()
    }
  })

  it('discovers later hosts on a timer, on returning online and on focus, then stops on logout', async () => {
    vi.useFakeTimers()
    try {
      await registry.start()
      const list = vi.mocked(contracts.kivioLinkCloudApi.listEnvironments)
      list.mockResolvedValueOnce([])
      await registry.setCloudSession(account('user'))
      expect(registry.getSnapshot().entries).toHaveLength(0)
      await vi.advanceTimersByTimeAsync(15_000)
      expect(registry.getSupervisor('mac')).toBeDefined()
      window.dispatchEvent(new Event('offline'))
      await vi.advanceTimersByTimeAsync(60_000)
      expect(list).toHaveBeenCalledTimes(2)
      expect(registry.getSnapshot().cloudStatus).toBe('offline')
      list.mockResolvedValue([host('mac'), host('win')])
      window.dispatchEvent(new Event('online'))
      await vi.advanceTimersByTimeAsync(0)
      expect(registry.getSupervisor('win')).toBeDefined()
      window.dispatchEvent(new Event('focus'))
      await vi.advanceTimersByTimeAsync(0)
      expect(list).toHaveBeenCalledTimes(4)
      await registry.signOutKivioLink()
      await vi.advanceTimersByTimeAsync(60_000)
      expect(list).toHaveBeenCalledTimes(4)
    } finally {
      vi.useRealTimers()
    }
  })

  it('shares a pre-expiry renewal and persists the rotated pair outside the snapshot', async () => {
    const refresh = vi.spyOn(contracts.kivioLinkCloudApi, 'refreshSession').mockResolvedValue({
      accessToken: 'access-2', refreshToken: 'refresh-2', expiresIn: 3600,
    })
    await registry.setCloudSession({ ...account('u'), refreshToken: 'refresh-1', expiresAt: Date.now() + 180_000 })
    vi.useFakeTimers()
    try {
      vi.setSystemTime(Date.now() + 120_000)
      const op = vi.fn(async (token: string) => token)
      await Promise.all([registry.refreshCloudEnvironments(), registry.withCloudAccess(op)])
      expect(refresh).toHaveBeenCalledTimes(1)
      expect(op).toHaveBeenCalledWith('access-2')
      expect(JSON.parse(store.get('cloud_session')!)).toMatchObject({ accessToken: 'access-2', refreshToken: 'refresh-2' })
      expect(JSON.stringify(registry.getSnapshot())).not.toMatch(/access-2|refresh-2/)
    } finally {
      vi.useRealTimers()
    }
  })

  it('retries one rejected account token without treating a device refusal as an account failure', async () => {
    const refresh = vi.spyOn(contracts.kivioLinkCloudApi, 'refreshSession').mockResolvedValue({
      accessToken: 'next', refreshToken: 'rotated', expiresIn: 3600,
    })
    await registry.setCloudSession({ ...account('u'), refreshToken: 'old' })
    const list = vi.mocked(contracts.kivioLinkCloudApi.listEnvironments)
    list.mockRejectedValueOnce(new contracts.KivioLinkHttpError({ status: 401, reason: 'invalid_bearer', message: 'expired' }))
    await registry.refreshCloudEnvironments()
    expect(list.mock.calls.at(-1)?.[0].accessToken).toBe('next')
    const denied = new contracts.KivioLinkHttpError({ status: 401, reason: 'invalid_dpop', message: 'bad proof' })
    const command = vi.fn().mockRejectedValue(denied)
    await expect(registry.withCloudAccess(command)).rejects.toBe(denied)
    expect(command).toHaveBeenCalledTimes(1)
    expect(refresh).toHaveBeenCalledTimes(1)
    expect(registry.getSnapshot().cloudStatus).toBe('ready')
  })

  it('preserves the cached catalog on temporary failure and offers sign-in only for an expired grant', async () => {
    await registry.setCloudSession({ ...account('u'), refreshToken: 'old' })
    const rejected = new contracts.KivioLinkHttpError({ status: 401, reason: 'invalid_bearer', message: 'expired' })
    vi.mocked(contracts.kivioLinkCloudApi.listEnvironments).mockRejectedValueOnce(rejected).mockRejectedValueOnce(rejected)
    vi.spyOn(contracts.kivioLinkCloudApi, 'refreshSession')
      .mockRejectedValueOnce(new Error('timeout'))
      .mockRejectedValueOnce(new contracts.KivioLinkHttpError({ status: 400, reason: 'invalid_grant', message: 'expired' }))
    await expect(registry.refreshCloudEnvironments()).rejects.toThrow('timeout')
    expect(registry.getSnapshot().cloudStatus).toBe('unavailable')
    expect(registry.getSupervisor('mac')).toBeDefined()
    await expect(registry.refreshCloudEnvironments()).rejects.toMatchObject({ status: 401 })
    expect(registry.getSnapshot().cloudStatus).toBe('expired')
    expect(registry.getCloudAccessToken()).toBeNull()
    await registry.setCloudSession(account('u'))
    expect(registry.getSnapshot().cloudStatus).toBe('ready')
  })

  it('discards a late token rotation after sign-out', async () => {
    await registry.setCloudSession({ ...account('u'), refreshToken: 'old' })
    const pending = deferred<{ accessToken: string; refreshToken: string; expiresIn: number }>()
    const renew = vi.spyOn(contracts.kivioLinkCloudApi, 'refreshSession').mockReturnValue(pending.promise)
    vi.mocked(contracts.kivioLinkCloudApi.listEnvironments).mockRejectedValueOnce(
      new contracts.KivioLinkHttpError({ status: 401, reason: 'invalid_bearer', message: 'expired' }))
    const listing = registry.refreshCloudEnvironments()
    await vi.waitFor(() => expect(renew).toHaveBeenCalledOnce())
    const signingOut = registry.signOutKivioLink()
    pending.resolve({ accessToken: 'late', refreshToken: 'late-refresh', expiresIn: 3600 })
    await Promise.all([listing, signingOut])
    expect(store.has('cloud_session')).toBe(false)
    expect(registry.getSnapshot().cloudUser).toBeNull()
  })

  it('keeps host machine kinds through bootstrap and an offline discovery refresh', async () => {
    const descriptor = (environmentId: string, machine: string) => ({
      environmentId, label: environmentId, serverVersion: '1', capabilities: {},
      platform: { os: 'darwin', arch: 'arm64', machine },
    })
    vi.spyOn(contracts, 'safeIsTauriRuntime').mockReturnValue(true)
    vi.spyOn(contracts, 'getPrimaryLocalBootstrap').mockResolvedValue({
      environmentId: 'local', label: 'Desk', reusedDaemon: false,
      httpBaseUrl: 'http://localhost', wsBaseUrl: 'ws://localhost', descriptor: descriptor('local', 'desktop'),
    })
    await registry.start()
    expect(registry.getSnapshot().entries[0]?.machine).toBe('desktop')
    await registry.setCloudSession(account('user'))
    vi.mocked(contracts.kivioLinkCloudApi.listEnvironments)
      .mockResolvedValueOnce([{ ...host('mac'), descriptor: descriptor('mac', 'laptop') }])
      .mockResolvedValueOnce([{ ...host('mac'), status: 'offline' }])
    await registry.refreshCloudEnvironments()
    await registry.refreshCloudEnvironments()
    expect(registry.getSnapshot().entries.find(e => e.target.environmentId === 'mac')?.machine).toBe('laptop')
  })

  it('retires delisted registrations and their caches but keeps offline hosts across a restart', async () => {
    const cache = createBrowserShellCacheStorage()
    await cache.save('mac', normalizeShellSnapshot({ snapshotSequence: 2 }))
    await registry.setCloudSession(account('user'))
    const mac = registry.getSupervisor('mac')
    vi.mocked(contracts.kivioLinkCloudApi.listEnvironments)
      .mockRejectedValueOnce(new Error('timeout'))
      .mockResolvedValueOnce([{ ...host('mac'), status: 'offline' }])
      .mockResolvedValue([])
    await expect(registry.refreshCloudEnvironments()).rejects.toThrow('timeout')
    await registry.refreshCloudEnvironments()
    expect(registry.getSupervisor('mac')).toBe(mac)
    await registry.refreshCloudEnvironments()
    expect(registry.getSupervisor('mac')).toBeUndefined()
    expect(await cache.load('mac')).toBeNull()
    registry.dispose()
    registry = new EnvironmentRegistry({ driver: registry.driver })
    await registry.start()
    expect(registry.getSnapshot().entries).toEqual([])
  })

  it('adds a fallback only on request and keeps independent direct pairing after unlink', async () => {
    store.set('catalog', JSON.stringify({ entries: [{ ...direct('manual'), enabled: true }] }))
    await registry.start()
    await registry.setCloudSession(account('user'))
    await registry.vault.putDirect('manual', { kind: 'BearerCredential', token: 'manual' })
    const routes = () => connectionRoutes(registry.getSnapshot().entries[0]!)
    expect(routes()).toEqual([direct('manual')])
    await registry.addCloudRoute('mac')
    await registry.addCloudRoute('mac')
    expect(routes().map(route => route.target.kind)).toEqual(['Direct', 'KivioLink'])
    vi.mocked(contracts.kivioLinkCloudApi.listEnvironments).mockResolvedValue([])
    await registry.refreshCloudEnvironments()
    expect(routes()).toEqual([direct('manual')])
    expect(await registry.vault.getDirect('manual')).toMatchObject({ token: 'manual' })
    await expect(registry.addCloudRoute('mac')).rejects.toThrow()
  })

  it('receives catalog changes without adopting the other tab’s selected environment', async () => {
    store.set('catalog', JSON.stringify({ entries: [{ ...direct('manual'), enabled: true }] }))
    await registry.start()
    const next = { target: { kind: 'KivioLink', environmentId: 'win', label: 'Win' }, enabled: true, profile: null }
    window.dispatchEvent(new StorageEvent('storage', {
      key: contracts.browserClientStoreKey('catalog'),
      newValue: JSON.stringify({ entries: [...registry.getSnapshot().entries, next], activeEnvironmentId: 'win' }),
    }))
    expect(registry.getSnapshot().defaultEnvironmentId).toBe('mac')
    expect(registry.getSupervisor('win')).toBeDefined()
    expect(sessionStorage.getItem('kivio:active-environment')).toBeNull()
    expect(contracts.clientPrivateStoreWrite).not.toHaveBeenCalled()
    const logout = vi.fn()
    registry.onBrowserSignOut(logout)
    window.dispatchEvent(new StorageEvent('storage', { key: contracts.browserClientStoreKey('credentials') }))
    expect(registry.getSupervisor('win')).toBeUndefined()
    expect(logout).toHaveBeenCalledTimes(1)
    expect(sessionStorage.getItem('kivio:active-environment')).toBeNull()
  })

  it('revokes a live grant before removing browser credentials, even at storage capacity', async () => {
    await registry.setCloudSession(account('user'))
    await registry.vault.putDirect('a', { kind: 'BearerCredential', token: 'a' })
    const fetchAuthorized = vi.fn().mockResolvedValue(Response.json({ ok: true }))
    vi.spyOn(registry.getSupervisor('mac')!, 'getSession').mockReturnValue({
      prepared: { environmentId: 'mac' }, fetchAuthorized,
    } as unknown as EnvironmentRpcSession)
    vi.mocked(contracts.clientPrivateStoreWrite).mockImplementation(async (key, value) => {
      if (value !== null) throw new Error('full')
      store.delete(key)
    })
    await expect(registry.signOutRemoteWeb()).resolves.toEqual({ unconfirmed: false })
    expect(fetchAuthorized).toHaveBeenCalledWith('/api/v1/auth/logout',
      expect.objectContaining({ method: 'POST', credentials: 'omit' }))
    expect(store.size).toBe(0)
    expect(await registry.vault.getDirect('a')).toBeNull()
    expect(registry.getSupervisor('mac')).toBeUndefined()
  })

  it('reports unconfirmed revocation after offline logout and surfaces failed local deletion', async () => {
    await registry.setCloudSession(account('user'))
    await expect(registry.signOutRemoteWeb()).resolves.toEqual({ unconfirmed: true })
    vi.mocked(contracts.clientPrivateStoreWrite).mockRejectedValue(new contracts.ClientStorageError())
    await expect(registry.signOutRemoteWeb()).rejects.toBeInstanceOf(contracts.ClientStorageError)
  })

  it('rolls back a failed catalog save before publishing or dialing a new pairing', async () => {
    await registry.start()
    vi.spyOn(registry.auth, 'exchangeDirectPairingCode').mockResolvedValue({
      descriptor: {
        environmentId: 'mac', label: 'Mac', serverVersion: 'test',
        platform: { os: 'darwin', arch: 'arm64' }, capabilities: {},
      },
      credential: { kind: 'DpopCredential', accessToken: 'test-session', expiresAtEpochMs: 12345 },
    })
    vi.mocked(contracts.clientPrivateStoreWrite).mockImplementation(async (key, value) => {
      if (key === 'catalog') throw new contracts.ClientStorageError()
      if (value !== null) store.set(key, value)
    })
    await expect(registry.pairDirectEnvironment({
      httpBaseUrl: 'https://mac.example.org', pairingCode: 'code',
    })).rejects.toBeInstanceOf(contracts.ClientStorageError)
    expect(registry.getSupervisor('mac')).toBeUndefined()
    expect(registry.getSnapshot().entries).toEqual([])
    expect(store.get('credentials')).not.toContain('test-session')
  })

  it('shares startup, permits retry after a failed read and unregisters browser listeners', async () => {
    const wake = vi.spyOn(registry, 'broadcastWakeup')
    vi.mocked(contracts.clientPrivateStoreRead).mockRejectedValueOnce(new Error('storage unavailable'))
    await expect(registry.start()).rejects.toThrow('storage unavailable')
    await Promise.all([registry.start(), registry.start()])
    document.dispatchEvent(new Event('visibilitychange'))
    expect(wake).toHaveBeenCalledTimes(1)
    registry.dispose()
    document.dispatchEvent(new Event('visibilitychange'))
    expect(wake).toHaveBeenCalledTimes(1)
  })

  it('does not restore an account or create new supervisors after disposal during startup', async () => {
    const pending = deferred<string>()
    vi.mocked(contracts.clientPrivateStoreRead).mockImplementation(key =>
      key === 'cloud_session' ? pending.promise : Promise.resolve(null))
    const opening = registry.start()
    registry.dispose()
    pending.resolve(JSON.stringify(account('old')))
    await opening
    expect(registry.getCloudAccessToken()).toBeNull()
    expect(registry.getSupervisor('mac')).toBeUndefined()
    expect(contracts.kivioLinkCloudApi.listEnvironments).not.toHaveBeenCalled()
  })

  it('ignores a stale account listing and removes already adopted hosts on account switch', async () => {
    await registry.setCloudSession(account('old'))
    const pending = deferred<contracts.KivioLinkCloudEnvironment[]>()
    vi.mocked(contracts.kivioLinkCloudApi.listEnvironments)
      .mockReturnValueOnce(pending.promise)
      .mockResolvedValueOnce([host('win')])
    const refresh = registry.refreshCloudEnvironments()
    await registry.setCloudSession(account('new'))
    pending.resolve([host('old-host')])
    await refresh
    expect(registry.getSnapshot().cloudEnvironments).toEqual([host('win')])
    expect(registry.getSnapshot().entries.map(e => e.target.environmentId)).toEqual(['win'])
    expect(registry.getSnapshot().defaultEnvironmentId).not.toBe('mac')
    expect(registry.getSupervisor('mac')).toBeUndefined()
  })

  it('retains the newest listing even when an older refresh finishes last', async () => {
    await registry.setCloudSession(account('user'))
    const pending = deferred<contracts.KivioLinkCloudEnvironment[]>()
    vi.mocked(contracts.kivioLinkCloudApi.listEnvironments).mockReturnValueOnce(pending.promise)
    const slow = registry.refreshCloudEnvironments()
    await registry.refreshCloudEnvironments()
    pending.resolve([host('late')])
    await slow
    expect(registry.getSupervisor('late')).toBeUndefined()
    expect(registry.getSnapshot().cloudEnvironments).toEqual([host('mac')])
  })

  it('removes account-linked routes and credentials while retaining manual access at sign-out', async () => {
    const cache = createBrowserShellCacheStorage()
    const summary = normalizeShellSnapshot({ snapshotSequence: 3, bots: [{ id: 'local-bot' }] })
    await cache.save('mac', summary)
    store.set('catalog', JSON.stringify({ entries: [{
      target: { kind: 'KivioLink', environmentId: 'mac', label: 'Mac' },
      profile: null,
      enabled: true,
      alternateRoutes: [direct('manual'), direct('paired', 'kivio-link')],
    }] }))
    await registry.start()
    await registry.vault.putDirect('paired', { kind: 'BearerCredential', token: 'old' })
    await registry.vault.putDirect('manual', { kind: 'BearerCredential', token: 'manual' })
    const previous = registry.getSupervisor('mac')!
    const update = vi.spyOn(previous, 'updateEntry')
    await registry.signOutKivioLink()
    expect(update).toHaveBeenCalledOnce()
    expect(connectionRoutes(previous.getEntry())).toEqual([direct('manual')])
    expect(connectionRoutes(registry.getSnapshot().entries[0])).toEqual([direct('manual')])
    expect(await registry.vault.getDirect('paired')).toBeNull()
    expect(await registry.vault.getDirect('manual')).toMatchObject({ token: 'manual' })
    expect((await cache.load('mac'))?.snapshot).toEqual(summary)
    await registry.removeEnvironment('mac')
    expect(await cache.load('mac')).toBeNull()
  })

  it('never restores a removed account’s cached summary when another account connects to the same host', async () => {
    const cache = createBrowserShellCacheStorage()
    await cache.save('mac', normalizeShellSnapshot({ snapshotSequence: 5, bots: [{ id: 'prior-bot' }] }))
    await registry.setCloudSession(account('old'))
    expect(registry.getShellState('mac').snapshot?.bots[0].id).toBe('prior-bot')
    await registry.setCloudSession(account('new'))
    expect(registry.getSupervisor('mac')).toBeDefined()
    expect(registry.getShellState('mac').snapshot).toBeNull()
    expect(await cache.load('mac')).toBeNull()
  })

  it('does not lose concurrent credential changes or restore deleted credentials on reopen', async () => {
    await Promise.all(['a', 'b'].map(token =>
      registry.vault.putDirect(token, { kind: 'BearerCredential', token })))
    expect(await registry.vault.getDirect('a')).toMatchObject({ token: 'a' })
    await Promise.all([
      registry.vault.removeDirect('a'),
      registry.vault.putDirect('c', { kind: 'BearerCredential', token: 'c' }),
    ])
    const reopened = new EnvironmentRegistry()
    expect(await reopened.vault.getDirect('a')).toBeNull()
    expect(await reopened.vault.getDirect('b')).toMatchObject({ token: 'b' })
    expect(await reopened.vault.getDirect('c')).toMatchObject({ token: 'c' })
    reopened.dispose()
  })

  it('retries a failed private read without replacing existing credentials with an empty store', async () => {
    store.set('credentials', JSON.stringify({ direct: { prior: { kind: 'BearerCredential', token: 'prior' } } }))
    vi.mocked(contracts.clientPrivateStoreRead).mockRejectedValueOnce(new Error('private read failed'))
    await expect(registry.vault.removeDirect('other')).rejects.toThrow('private read failed')
    expect(contracts.clientPrivateStoreWrite).not.toHaveBeenCalled()
    await registry.vault.putDirect('new', { kind: 'BearerCredential', token: 'new' })
    expect(await registry.vault.getDirect('prior')).toMatchObject({ token: 'prior' })
  })

  it('does not expose or overwrite malformed credential documents', async () => {
    const damaged = '{"direct": {"a": sensitive-material'
    store.set('credentials', damaged)
    await expect(registry.vault.removeDirect('a')).rejects.toThrow(/^Invalid saved environment credentials$/)
    expect(store.get('credentials')).toBe(damaged)
    expect(contracts.clientPrivateStoreWrite).not.toHaveBeenCalled()
  })

  it('does not publish a credential that failed to persist and permits a later write', async () => {
    vi.mocked(contracts.clientPrivateStoreWrite).mockRejectedValueOnce(new Error('write failed'))
    await expect(registry.vault.putDirect('a', { kind: 'BearerCredential', token: 'unsaved' }))
      .rejects.toThrow('write failed')
    expect(await registry.vault.getDirect('a')).toBeNull()
    await registry.vault.putDirect('a', { kind: 'BearerCredential', token: 'saved' })
    expect(await registry.vault.getDirect('a')).toMatchObject({ token: 'saved' })
  })

  it('keeps offline startup usable without hiding an explicit account refresh failure', async () => {
    store.set('cloud_session', JSON.stringify(account('offline')))
    vi.mocked(contracts.kivioLinkCloudApi.listEnvironments).mockRejectedValue(new Error('offline'))
    await registry.start()
    expect(registry.getSnapshot().cloudUser?.id).toBe('offline')
    await expect(registry.refreshCloudEnvironments()).rejects.toThrow('offline')
  })

  it('never publishes a deleted connection’s settings or resources into a replacement with the same ID', async () => {
    await registry.setCloudSession(account('user'))
    const resource = deferred<{ cpuCount: number }>()
    const settings = deferred<SettingsSnapshot>()
    const session = {
      invokeRpc: (cmd: string) => cmd === 'get_settings' ? settings.promise : resource.promise,
    } as EnvironmentRpcSession
    vi.spyOn(registry.getSupervisor('mac')!, 'getSession').mockReturnValue(session)
    const refresh = registry.refreshHostResources()
    const read = registry.readEnvironmentSettings('mac')
    await registry.removeEnvironment('mac')
    await registry.adoptRemovedCloudEnvironment('mac')
    resource.resolve({ cpuCount: 99 })
    settings.resolve({} as SettingsSnapshot)
    await refresh
    await expect(read).rejects.toMatchObject({ name: 'AbortError' })
    expect(registry.getSnapshot().resources.mac).toBeUndefined()
  })

  it('detaches synchronously and does not remove a replacement while old credential cleanup is pending', async () => {
    const cache = createBrowserShellCacheStorage()
    await cache.save('mac', normalizeShellSnapshot({ snapshotSequence: 10 }))
    await registry.setCloudSession(account('user'))
    const pending = deferred<void>()
    vi.spyOn(registry.vault, 'removeRelayToken').mockReturnValueOnce(pending.promise)
    const removal = registry.removeEnvironment('mac')
    await registry.adoptRemovedCloudEnvironment('mac')
    expect(registry.getShellState('mac').snapshot).toBeNull()
    const next = normalizeShellSnapshot({ snapshotSequence: 12 })
    await cache.save('mac', next)
    pending.resolve()
    await removal
    expect((await cache.load('mac'))?.snapshot).toEqual(next)
    expect(registry.getSupervisor('mac')).toBeDefined()
    expect(registry.getSnapshot().entries.map(e => e.target.environmentId)).toEqual(['mac'])
  })
})
