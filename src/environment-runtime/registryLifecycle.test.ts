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
    vi.spyOn(contracts.kivioLinkCloudApi, 'watchEnvironmentEvents').mockRejectedValue(
      new contracts.KivioLinkHttpError({ status: 404, message: 'Not Found' }),
    )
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

  it('rejects pairLearnedRouteDirectly for plain HTTP non-Tailscale and loopback Kivio Link routes before minting a pairing code', async () => {
    const httpLanRouteId = 'learned:mac:http://192.168.1.50:3773'
    const loopbackRouteId = 'learned:mac:http://127.0.0.1:3773'
    const tailscaleRouteId = 'learned:mac:http://100.64.0.12:3773'
    store.set('catalog', JSON.stringify({
      entries: [{
        target: { kind: 'KivioLink', environmentId: 'mac', label: 'Mac' },
        profile: null,
        enabled: true,
        alternateRoutes: [
          {
            target: { kind: 'Direct', environmentId: 'mac', label: 'Mac', connectionId: httpLanRouteId },
            profile: {
              kind: 'DirectProfile',
              connectionId: httpLanRouteId,
              environmentId: 'mac',
              label: 'Mac',
              httpBaseUrl: 'http://192.168.1.50:3773/',
              wsBaseUrl: 'ws://192.168.1.50:3773/',
              learned: true,
              authorization: 'kivio-link',
            },
          },
          {
            target: { kind: 'Direct', environmentId: 'mac', label: 'Mac', connectionId: loopbackRouteId },
            profile: {
              kind: 'DirectProfile',
              connectionId: loopbackRouteId,
              environmentId: 'mac',
              label: 'Mac',
              httpBaseUrl: 'http://127.0.0.1:3773/',
              wsBaseUrl: 'ws://127.0.0.1:3773/',
              learned: true,
              authorization: 'kivio-link',
            },
          },
          {
            target: { kind: 'Direct', environmentId: 'mac', label: 'Mac', connectionId: tailscaleRouteId },
            profile: {
              kind: 'DirectProfile',
              connectionId: tailscaleRouteId,
              environmentId: 'mac',
              label: 'Mac',
              httpBaseUrl: 'http://100.64.0.12:3773/',
              wsBaseUrl: 'ws://100.64.0.12:3773/',
              learned: true,
              authorization: 'kivio-link',
              network: 'tailscale',
            },
          },
        ],
      }],
    }))
    await registry.start()
    const invokeRpc = vi.fn(async () => ({ code: 'MINTED-CODE' }))
    vi.spyOn(registry.getSupervisor('mac')!, 'getSession').mockReturnValue({
      prepared: { environmentId: 'mac' },
      invokeRpc,
    } as unknown as EnvironmentRpcSession)

    await expect(registry.pairLearnedRouteDirectly('mac', httpLanRouteId))
      .rejects.toMatchObject({ _tag: 'ConnectionBlockedError', reason: 'configuration' })
    await expect(registry.pairLearnedRouteDirectly('mac', loopbackRouteId))
      .rejects.toMatchObject({ _tag: 'ConnectionBlockedError', reason: 'configuration' })
    expect(invokeRpc).not.toHaveBeenCalled()

    // Tailscale learned route IS permitted to proceed to pairing code minting & exchange.
    vi.spyOn(registry.auth, 'exchangeDirectPairingCode').mockResolvedValue({
      descriptor: {
        environmentId: 'mac',
        label: 'Mac',
        serverVersion: '4.0.9',
        platform: { os: 'darwin', arch: 'arm64' },
        capabilities: {},
      },
      credential: { kind: 'DpopCredential', accessToken: 'ts-tok', expiresAtEpochMs: Date.now() + 60_000 },
    })
    await registry.pairLearnedRouteDirectly('mac', tailscaleRouteId)
    expect(invokeRpc).toHaveBeenCalledWith('remote_web_create_pairing', {
      preferredBaseUrl: 'http://100.64.0.12:3773/',
      bindToSessionKey: true,
    })
  })

  it('unifies desktop host enrollment on sign-in, startup, account switch, and sign-out while respecting userDisabled', async () => {
    vi.spyOn(contracts, 'safeIsTauriRuntime').mockReturnValue(true)
    vi.spyOn(contracts, 'getPrimaryLocalBootstrap').mockResolvedValue({
      environmentId: 'env-local-pc',
      label: 'ZMGIDD',
      httpBaseUrl: 'http://127.0.0.1:3773',
      wsBaseUrl: 'ws://127.0.0.1:3773',
      reusedDaemon: false,
    })
    let hostSnap: contracts.KivioLinkHostSnapshot = contracts.normalizeKivioLinkHostSnapshot({
      environmentId: 'env-local-pc',
      label: 'ZMGIDD',
      enabled: false,
      userDisabled: false,
      linked: false,
      tunnelConnected: false,
      relayUrl: contracts.DEFAULT_KIVIO_LINK_PUBLIC_URL,
      pendingDevices: [],
      approvedDevices: [],
    })
    vi.spyOn(contracts.hostKivioLinkApi, 'subscribeChanged').mockResolvedValue(() => {})
    vi.spyOn(contracts.hostKivioLinkApi, 'snapshot').mockImplementation(async () => hostSnap)
    const updateSpy = vi.spyOn(contracts.hostKivioLinkApi, 'update').mockImplementation(async (patch) => {
      if (patch.unlink) {
        hostSnap = {
          ...hostSnap,
          linked: false,
          linkedEmail: null,
          cloudUserId: null,
          tunnelConnected: false,
          config: { ...hostSnap.config, enabled: false, userDisabled: false },
        }
      } else if (patch.enabled) {
        hostSnap = {
          ...hostSnap,
          linked: true,
          linkedEmail: patch.cloudEmail ?? hostSnap.linkedEmail ?? null,
          cloudUserId: patch.cloudToken === 'test-acct-b' ? 'acct-b' : 'acct-a',
          tunnelConnected: true,
          config: { ...hostSnap.config, enabled: true, userDisabled: false },
        }
      }
      return hostSnap
    })
    const setClientLabelSpy = vi.spyOn(registry.auth, 'setClientLabel')

    await registry.start()
    expect(setClientLabelSpy).toHaveBeenCalledWith('ZMGIDD')

    // Transient listEnvironments error must NOT fail setCloudSession, and host still enrolls with cloudEmail
    vi.mocked(contracts.kivioLinkCloudApi.listEnvironments)
      .mockRejectedValueOnce(new Error('temporary relay hiccup'))
      .mockResolvedValue([host('mac')])
    await expect(registry.setCloudSession(account('acct-a'))).resolves.toMatchObject({ id: 'acct-a' })
    expect(updateSpy).toHaveBeenCalledWith(expect.objectContaining({
      enabled: true,
      cloudToken: 'test-acct-a',
      cloudEmail: 'acct-a@example.org',
    }))
    expect(hostSnap.linked).toBe(true)
    expect(hostSnap.cloudUserId).toBe('acct-a')

    // Account switch A -> B unlinks with Account A token + expectedCloudUserId first, then enrolls Account B
    updateSpy.mockClear()
    await registry.setCloudSession(account('acct-b'))
    expect(updateSpy).toHaveBeenNthCalledWith(1, {
      unlink: true,
      cloudToken: 'test-acct-a',
      expectedCloudUserId: 'acct-a',
    })
    expect(updateSpy).toHaveBeenNthCalledWith(2, expect.objectContaining({
      enabled: true,
      cloudToken: 'test-acct-b',
      cloudEmail: 'acct-b@example.org',
    }))
    expect(hostSnap.cloudUserId).toBe('acct-b')

    // Sign out unlinks the local host cleanly with the old token + expectedCloudUserId
    updateSpy.mockClear()
    await registry.signOutKivioLink()
    expect(updateSpy).toHaveBeenCalledWith({
      unlink: true,
      cloudToken: 'test-acct-b',
      expectedCloudUserId: 'acct-b',
    })
    expect(hostSnap.linked).toBe(false)

    // Respect userDisabled: true on startup restore — do NOT auto-enable host
    updateSpy.mockClear()
    hostSnap = { ...hostSnap, config: { ...hostSnap.config, enabled: false, userDisabled: true } }
    store.set('cloud_session', JSON.stringify(account('acct-b')))
    registry.dispose()
    registry = new EnvironmentRegistry({ driver: registry.driver })
    await registry.start()
    await Promise.resolve()
    expect(updateSpy).not.toHaveBeenCalled()
  })

  it('clears removedRelayIds on cold sign-in, exposes hiddenCloudEnvironments, updates KivioLink labels, and wakes backoff supervisors on online', async () => {
    store.set('catalog', JSON.stringify({ entries: [], removedRelayEnvironmentIds: ['zmair'] }))
    vi.mocked(contracts.kivioLinkCloudApi.listEnvironments).mockResolvedValue([
      { environmentId: 'zmair', label: 'ZMair', status: 'online' },
    ])
    await registry.start()
    expect(registry.getSnapshot().removedRelayEnvironmentIds).toEqual(['zmair'])

    // Fresh cold sign-in clears removedRelayIds so previously removed devices reappear immediately
    await registry.setCloudSession(account('user'))
    expect(registry.getSnapshot().removedRelayEnvironmentIds).toEqual([])
    expect(registry.getSnapshot().entries.map((e) => e.target.environmentId)).toEqual(['zmair'])

    // Removing while signed in records zmair as hiddenCloudEnvironments until restored
    await registry.removeEnvironment('zmair')
    expect(registry.getSnapshot().entries).toEqual([])
    expect(registry.getSnapshot().hiddenCloudEnvironments.map((e) => e.environmentId)).toEqual(['zmair'])

    // Restoring adopts zmair back
    await registry.adoptRemovedCloudEnvironment('zmair')
    expect(registry.getSnapshot().hiddenCloudEnvironments).toEqual([])
    expect(registry.getSnapshot().entries.map((e) => e.target.environmentId)).toEqual(['zmair'])

    // Supervisor in backoff does NOT reset backoff on repeated online -> online polls,
    // DOES wake immediately on offline -> online transition, AND updates label dynamically
    const sup = registry.getSupervisor('zmair')!
    vi.spyOn(sup, 'getState').mockReturnValue({
      desired: true,
      network: 'online',
      phase: 'backoff',
      stage: null,
      attempt: 2,
      generation: 1,
      lastFailure: null,
      retryAt: Date.now() + 10_000,
      activeRouteId: null,
      refusedRouteIds: [],
    })
    const retryNowSpy = vi.spyOn(sup, 'retryNow')
    vi.mocked(contracts.kivioLinkCloudApi.listEnvironments).mockResolvedValueOnce([
      { environmentId: 'zmair', label: 'ZMair Studio', status: 'online' },
    ])
    await registry.refreshCloudEnvironments()
    expect(retryNowSpy).not.toHaveBeenCalled()
    expect(registry.getSnapshot().entries.find((e) => e.target.environmentId === 'zmair')?.target.label).toBe('ZMair Studio')

    // Transition offline -> online wakes the backed-off supervisor once
    vi.mocked(contracts.kivioLinkCloudApi.listEnvironments)
      .mockResolvedValueOnce([{ environmentId: 'zmair', label: 'ZMair Studio', status: 'offline' }])
      .mockResolvedValueOnce([{ environmentId: 'zmair', label: 'ZMair Studio', status: 'online' }])
    await registry.refreshCloudEnvironments()
    expect(retryNowSpy).not.toHaveBeenCalled()
    await registry.refreshCloudEnvironments()
    expect(retryNowSpy).toHaveBeenCalledOnce()
  })

  it('forwards refreshToken on signInKivioLink, serializes sign-out unlink before re-sign-in, and syncs local/promoted labels', async () => {
    vi.spyOn(contracts, 'safeIsTauriRuntime').mockReturnValue(true)
    vi.spyOn(contracts, 'getPrimaryLocalBootstrap').mockResolvedValue({
      environmentId: 'env-local',
      label: 'Old Desk',
      httpBaseUrl: 'http://127.0.0.1:3773',
      wsBaseUrl: 'ws://127.0.0.1:3773',
      reusedDaemon: false,
    })
    let emitHostChanged: (snap: contracts.KivioLinkHostSnapshot) => void = () => {}
    vi.spyOn(contracts.hostKivioLinkApi, 'subscribeChanged').mockImplementation(async (handler) => {
      emitHostChanged = handler
      return () => { emitHostChanged = () => {} }
    })
    let hostSnap = contracts.normalizeKivioLinkHostSnapshot({
      environmentId: 'env-local',
      label: 'Old Desk',
      enabled: true,
      linked: true,
      cloudUserId: 'u-1',
      tunnelConnected: true,
    })
    vi.spyOn(contracts.hostKivioLinkApi, 'snapshot').mockImplementation(async () => hostSnap)
    const unlinkGate = deferred<contracts.KivioLinkHostSnapshot>()
    const callOrder: string[] = []
    vi.spyOn(contracts.hostKivioLinkApi, 'update').mockImplementation(async (patch) => {
      if (patch.unlink) {
        callOrder.push(`unlink:${patch.expectedCloudUserId ?? 'none'}`)
        return unlinkGate.promise
      }
      callOrder.push(`enroll:${patch.cloudToken ?? 'none'}`)
      hostSnap = { ...hostSnap, linked: true, cloudUserId: 'u-2', config: { ...hostSnap.config, enabled: true } }
      return hostSnap
    })
    const setClientLabelSpy = vi.spyOn(registry.auth, 'setClientLabel')

    await registry.start()

    // Host rename event updates both PrimaryLocal catalog label and auth client label
    emitHostChanged(
      contracts.normalizeKivioLinkHostSnapshot({
        environmentId: 'env-local',
        label: 'Renamed Studio',
        enabled: true,
        linked: true,
        cloudUserId: 'u-1',
        tunnelConnected: true,
      }),
    )
    expect(setClientLabelSpy).toHaveBeenCalledWith('Renamed Studio')
    expect(registry.getSnapshot().entries.find(e => e.target.environmentId === 'env-local')?.target.label).toBe('Renamed Studio')

    // signInKivioLink forwards refreshToken into cloud_session
    vi.spyOn(contracts.kivioLinkCloudApi, 'login').mockResolvedValueOnce({
      user: { id: 'u-1', email: 'u-1@example.org' },
      accessToken: 'acc-1',
      refreshToken: 'ref-1',
      expiresAt: new Date(Date.now() + 3600_000).toISOString(),
    })
    await registry.signInKivioLink({ email: 'u-1@example.org', password: 'pw' })
    expect(JSON.parse(store.get('cloud_session')!)).toMatchObject({
      accessToken: 'acc-1',
      refreshToken: 'ref-1',
    })

    // Promoted Direct route on a KivioLink-enrolled host still receives cloud label updates
    const entriesMap = (registry as unknown as { entries: Map<string, { target: { kind: string; environmentId: string; label: string; connectionId?: string }; profile: unknown; enabled: boolean; alternateRoutes?: unknown[] }> }).entries
    entriesMap.set('mac', {
      ...direct('learned-1', 'kivio-link'),
      enabled: true,
      alternateRoutes: [{ target: { kind: 'KivioLink', environmentId: 'mac', label: 'Mac' }, profile: null }],
    })
    vi.mocked(contracts.kivioLinkCloudApi.listEnvironments).mockResolvedValueOnce([
      { environmentId: 'mac', label: 'Mac Pro M4', status: 'online' },
    ])
    await registry.refreshCloudEnvironments()
    expect(registry.getSnapshot().entries.find(e => e.target.environmentId === 'mac')?.target.label).toBe('Mac Pro M4')

    // Slow sign-out unlink must complete before immediate re-sign-in enrolls the new account
    const signOutPromise = registry.signOutKivioLink()
    const reSignInPromise = registry.setCloudSession({
      user: { id: 'u-2', email: 'u-2@example.org' },
      accessToken: 'acc-2',
    })
    await vi.waitFor(() => expect(callOrder).toEqual(['unlink:u-1']))
    hostSnap = { ...hostSnap, linked: false, cloudUserId: null }
    unlinkGate.resolve(hostSnap)
    await Promise.all([signOutPromise, reSignInPromise])
    expect(callOrder).toEqual(['unlink:u-1', 'enroll:acc-2'])
  })

  it('serializes in-flight reconcile before sign-out unlink, recovers offline startup on online, and keeps switchLocalHost atomic', async () => {
    vi.spyOn(contracts, 'safeIsTauriRuntime').mockReturnValue(true)
    vi.spyOn(contracts, 'getPrimaryLocalBootstrap').mockResolvedValue({
      environmentId: 'env-local',
      label: 'Desk',
      httpBaseUrl: 'http://127.0.0.1:3773',
      wsBaseUrl: 'ws://127.0.0.1:3773',
      reusedDaemon: false,
    })
    let emitHostChanged: (snap: contracts.KivioLinkHostSnapshot) => void = () => {}
    vi.spyOn(contracts.hostKivioLinkApi, 'subscribeChanged').mockImplementation(async (handler) => {
      emitHostChanged = handler
      return () => { emitHostChanged = () => {} }
    })
    let hostSnap = contracts.normalizeKivioLinkHostSnapshot({
      environmentId: 'env-local',
      label: 'Desk',
      enabled: false,
      linked: false,
      tunnelConnected: false,
    })
    vi.spyOn(contracts.hostKivioLinkApi, 'snapshot').mockImplementation(async () => hostSnap)
    const enrollGate = deferred<contracts.KivioLinkHostSnapshot>()
    const events: string[] = []
    const updateSpy = vi.spyOn(contracts.hostKivioLinkApi, 'update').mockImplementation(async (patch) => {
      if (patch.unlink) {
        events.push(`unlink:${patch.expectedCloudUserId ?? 'force'}`)
        hostSnap = { ...hostSnap, linked: false, cloudUserId: null, config: { ...hostSnap.config, enabled: false } }
        // Emit intermediate unlinked event while switchLocalHostToCurrentAccount is active
        emitHostChanged(hostSnap)
        return hostSnap
      }
      events.push(`enroll:${patch.cloudToken}`)
      if (patch.cloudToken === 'test-user-a') {
        const res = await enrollGate.promise
        hostSnap = res
        return res
      }
      hostSnap = { ...hostSnap, linked: true, cloudUserId: 'user-b', config: { ...hostSnap.config, enabled: true } }
      return hostSnap
    })

    await registry.start()
    const signInA = registry.setCloudSession(account('user-a'))
    await vi.waitFor(() => expect(events).toEqual(['enroll:test-user-a']))

    // Sign out while User A's enroll is still in-flight: sign-out MUST wait for enroll A
    // to finish, then inspect snapshot() and unlink User A so the host never leaks User A's binding!
    const signOutA = registry.signOutKivioLink()
    enrollGate.resolve({
      ...hostSnap,
      linked: true,
      cloudUserId: 'user-a',
      config: { ...hostSnap.config, enabled: true },
    })
    await Promise.all([signInA, signOutA])
    expect(events).toEqual(['enroll:test-user-a', 'unlink:user-a'])
    expect(hostSnap.linked).toBe(false)

    // switchLocalHostToCurrentAccount keeps hostUnlinking true across unlink -> enroll
    // so intermediate subscribeChanged events do not trigger a competing reconcile
    await registry.setCloudSession(account('user-b'))
    events.length = 0
    hostSnap = { ...hostSnap, linked: true, cloudUserId: 'old-user', config: { ...hostSnap.config, enabled: true } }
    await registry.switchLocalHostToCurrentAccount()
    expect(events).toEqual(['unlink:force', 'enroll:test-user-b'])

    // Offline startup -> online event automatically reconciles local host binding
    events.length = 0
    hostSnap = { ...hostSnap, linked: false, cloudUserId: null, config: { ...hostSnap.config, enabled: false, userDisabled: false } }
    window.dispatchEvent(new Event('online'))
    await vi.waitFor(() => expect(events).toEqual(['enroll:test-user-b']))
    expect(updateSpy).toHaveBeenCalled()
  })

  it('restores hidden cloud devices immediately even while offline, wakes on generation/endpoint change and blocked not_linked, and syncs secondary window label read-only', async () => {
    vi.spyOn(contracts, 'safeIsTauriRuntime').mockReturnValue(true)
    vi.spyOn(contracts, 'getPrimaryLocalBootstrap').mockResolvedValue({
      environmentId: 'env-local',
      label: 'Primary Desk',
      httpBaseUrl: 'http://127.0.0.1:3773',
      wsBaseUrl: 'ws://127.0.0.1:3773',
      reusedDaemon: true,
    })
    let emitHostChanged: (snap: contracts.KivioLinkHostSnapshot) => void = () => {}
    vi.spyOn(contracts.hostKivioLinkApi, 'subscribeChanged').mockImplementation(async (handler) => {
      emitHostChanged = handler
      return () => { emitHostChanged = () => {} }
    })
    const hostUpdateSpy = vi.spyOn(contracts.hostKivioLinkApi, 'update')

    vi.mocked(contracts.kivioLinkCloudApi.listEnvironments).mockResolvedValue([
      {
        environmentId: 'zmair',
        label: 'ZMair',
        status: 'online',
        generation: 1,
        endpoint: { httpBaseUrl: 'https://relay.example/t/zmair-1', wsBaseUrl: 'wss://relay.example/t/zmair-1' },
      },
    ])
    await registry.start()
    await registry.setCloudSession(account('user'))

    // Secondary window updates PrimaryLocal label via subscribeChanged WITHOUT auto-binding host
    emitHostChanged(
      contracts.normalizeKivioLinkHostSnapshot({
        environmentId: 'env-local',
        label: 'Renamed Secondary Desk',
        enabled: false,
        linked: false,
        tunnelConnected: false,
      }),
    )
    expect(registry.getSnapshot().entries.find(e => e.target.environmentId === 'env-local')?.target.label).toBe('Renamed Secondary Desk')
    expect(hostUpdateSpy).not.toHaveBeenCalled()

    // Remove zmair, then restore while relay returns 500: device must reappear immediately from memory!
    await registry.removeEnvironment('zmair')
    expect(registry.getSnapshot().hiddenCloudEnvironments.map(e => e.environmentId)).toEqual(['zmair'])
    vi.mocked(contracts.kivioLinkCloudApi.listEnvironments).mockRejectedValueOnce(new Error('HTTP 503'))
    await registry.adoptRemovedCloudEnvironment('zmair')
    expect(registry.getSnapshot().entries.some(e => e.target.environmentId === 'zmair')).toBe(true)
    expect(registry.getSnapshot().hiddenCloudEnvironments).toEqual([])

    // Wakes backed-off supervisor when generation changes on online -> online
    const sup = registry.getSupervisor('zmair')!
    const getStateSpy = vi.spyOn(sup, 'getState').mockReturnValue({
      desired: true,
      network: 'online',
      phase: 'backoff',
      stage: null,
      attempt: 2,
      generation: 1,
      lastFailure: null,
      retryAt: Date.now() + 10_000,
      activeRouteId: null,
      refusedRouteIds: [],
    })
    const retrySpy = vi.spyOn(sup, 'retryNow')
    vi.mocked(contracts.kivioLinkCloudApi.listEnvironments).mockResolvedValueOnce([
      {
        environmentId: 'zmair',
        label: 'ZMair',
        status: 'online',
        generation: 2,
        endpoint: { httpBaseUrl: 'https://relay.example/t/zmair-1', wsBaseUrl: 'wss://relay.example/t/zmair-1' },
      },
    ])
    await registry.refreshCloudEnvironments()
    expect(retrySpy).toHaveBeenCalledTimes(1)

    // Wakes blocked (not_linked) supervisor when endpointUrl changes on online -> online
    const { ConnectionBlockedError } = await import('./model')
    getStateSpy.mockReturnValue({
      desired: true,
      network: 'online',
      phase: 'blocked',
      stage: null,
      attempt: 2,
      generation: 1,
      lastFailure: new ConnectionBlockedError({
        reason: 'permission',
        detail: 'not linked',
        failureCause: 'not_linked',
      }),
      retryAt: null,
      activeRouteId: null,
      refusedRouteIds: [],
    })
    vi.mocked(contracts.kivioLinkCloudApi.listEnvironments).mockResolvedValueOnce([
      {
        environmentId: 'zmair',
        label: 'ZMair',
        status: 'online',
        generation: 2,
        endpoint: { httpBaseUrl: 'https://relay.example/t/zmair-2', wsBaseUrl: 'wss://relay.example/t/zmair-2' },
      },
    ])
    await registry.refreshCloudEnvironments()
    expect(retrySpy).toHaveBeenCalledTimes(2)
  })

  it('streams SSE events in watchEnvironmentEvents, ignores keep-alive comments, and enforces read-inactivity watchdog', async () => {
    vi.mocked(contracts.kivioLinkCloudApi.watchEnvironmentEvents).mockRestore()
    vi.useFakeTimers()
    const encoder = new TextEncoder()
    try {
      let controller!: ReadableStreamDefaultController<Uint8Array>
      const body = new ReadableStream<Uint8Array>({
        start(ctrl) {
          controller = ctrl
        },
      })
      const fetchSpy = vi.spyOn(globalThis, 'fetch').mockResolvedValueOnce(
        new Response(body, {
          status: 200,
          headers: { 'Content-Type': 'text/event-stream' },
        }),
      )

      const received: contracts.KivioLinkDirectoryEvent[] = []
      const watchPromise = contracts.kivioLinkCloudApi.watchEnvironmentEvents({
        relayUrl: 'https://relay.example.org',
        accessToken: 'sse-tok-1',
        onEvent: (ev) => received.push(ev),
        watchdogTimeoutMs: 75_000,
      })

      await vi.advanceTimersByTimeAsync(0)
      expect(fetchSpy).toHaveBeenCalledWith(
        'https://relay.example.org/api/v1/environments/events',
        expect.objectContaining({
          method: 'GET',
          headers: {
            Authorization: 'Bearer sse-tok-1',
            Accept: 'text/event-stream',
          },
        }),
      )

      // Split CRLF event across chunks + keep-alive comment resets 75s watchdog
      controller.enqueue(encoder.encode('event: connected\r\ndata: {"type":"connected","seq":1,"keepAliveSeconds":25}\r\n\r'))
      await vi.advanceTimersByTimeAsync(50_000)
      controller.enqueue(encoder.encode('\n: keep-alive\n\n'))
      await vi.advanceTimersByTimeAsync(50_000)
      controller.enqueue(
        encoder.encode(
          'event: directory_changed\ndata: {"type":"directory_changed","seq":2,"reason":"tunnel_online","environmentId":"env-1","status":"online"}\n\n',
        ),
      )
      controller.close()
      await watchPromise

      expect(received).toEqual([
        { type: 'connected', seq: 1, keepAliveSeconds: 25 },
        {
          type: 'directory_changed',
          seq: 2,
          reason: 'tunnel_online',
          environmentId: 'env-1',
          status: 'online',
        },
      ])

      // Silent stream beyond watchdogTimeoutMs aborts and rejects
      const stalledBody = new ReadableStream<Uint8Array>({
        start() {},
      })
      fetchSpy.mockResolvedValueOnce(
        new Response(stalledBody, {
          status: 200,
          headers: { 'Content-Type': 'text/event-stream' },
        }),
      )
      const stalledPromise = contracts.kivioLinkCloudApi.watchEnvironmentEvents({
        relayUrl: 'https://relay.example.org',
        accessToken: 'sse-tok-1',
        onEvent: () => {},
        watchdogTimeoutMs: 1_000,
      })
      const stalledAssertion = expect(stalledPromise).rejects.toThrow(/timed out/i)
      await vi.advanceTimersByTimeAsync(1_100)
      await stalledAssertion
    } finally {
      vi.useRealTimers()
    }
  })

  it('uses SSE for 150ms burst coalescing, mid-flight follow-up refresh, 120s relaxed fallback polling, and silent 404 v0.1.0 fallback', async () => {
    vi.useFakeTimers()
    try {
      await registry.start()
      let emitEvent: ((ev: contracts.KivioLinkDirectoryEvent) => void) | null = null
      let lastSignal: AbortSignal | undefined
      const watchSpy = vi
        .mocked(contracts.kivioLinkCloudApi.watchEnvironmentEvents)
        .mockImplementation(
          ({ onEvent }, signal) =>
            new Promise<void>((_resolve, reject) => {
              emitEvent = onEvent
              lastSignal = signal
              signal?.addEventListener(
                'abort',
                () => reject(new DOMException('Aborted', 'AbortError')),
                { once: true },
              )
            }),
        )

      const listSpy = vi.mocked(contracts.kivioLinkCloudApi.listEnvironments)
      listSpy.mockResolvedValue([host('mac')])

      await registry.setCloudSession(account('sse-user'))
      expect(watchSpy).toHaveBeenCalledTimes(1)
      expect(listSpy).toHaveBeenCalledTimes(1)

      // Connected SSE relaxes fallback polling from 15s to 120s
      emitEvent!({ type: 'connected', seq: 1, keepAliveSeconds: 25 })
      await vi.advanceTimersByTimeAsync(60_000)
      expect(listSpy).toHaveBeenCalledTimes(1)
      await vi.advanceTimersByTimeAsync(60_000)
      expect(listSpy).toHaveBeenCalledTimes(2)

      // Burst of 3 directory_changed events within 150ms coalesces into 1 listEnvironments call
      emitEvent!({ type: 'directory_changed', seq: 2, reason: 'tunnel_online', environmentId: 'mac' })
      await vi.advanceTimersByTimeAsync(50)
      emitEvent!({ type: 'directory_changed', seq: 3, reason: 'descriptor_updated', environmentId: 'mac' })
      await vi.advanceTimersByTimeAsync(50)
      emitEvent!({ type: 'directory_changed', seq: 4, reason: 'preferences_updated', environmentId: 'mac' })
      await vi.advanceTimersByTimeAsync(149)
      expect(listSpy).toHaveBeenCalledTimes(2)
      await vi.advanceTimersByTimeAsync(2)
      expect(listSpy).toHaveBeenCalledTimes(3)

      // CRITICAL EDGE CASE: directory_changed arriving mid-flight sets discoveryPendingAfterInFlight
      // and triggers one immediate follow-up refresh when the in-flight refresh finishes!
      const inFlight = deferred<contracts.KivioLinkCloudEnvironment[]>()
      listSpy.mockReturnValueOnce(inFlight.promise)
      emitEvent!({ type: 'directory_changed', seq: 5, reason: 'tunnel_online', environmentId: 'win' })
      await vi.advanceTimersByTimeAsync(150)
      expect(listSpy).toHaveBeenCalledTimes(4)

      // Another event arrives while call #4 is still in flight; its 150ms debounce fires mid-flight
      emitEvent!({ type: 'directory_changed', seq: 6, reason: 'tunnel_online', environmentId: 'linux' })
      await vi.advanceTimersByTimeAsync(200)
      expect(listSpy).toHaveBeenCalledTimes(4)

      // Resolve call #4 -> follow-up call #5 runs automatically via microtask
      listSpy.mockResolvedValueOnce([host('mac'), host('win'), host('linux')])
      inFlight.resolve([host('mac'), host('win')])
      await vi.advanceTimersByTimeAsync(0)
      expect(listSpy).toHaveBeenCalledTimes(5)
      expect(registry.getSupervisor('linux')).toBeDefined()

      // Sign out aborts SSE stream immediately
      expect(lastSignal?.aborted).toBe(false)
      await registry.signOutKivioLink()
      expect(lastSignal?.aborted).toBe(true)

      // Legacy v0.1.0 relay returning 404 stops retrying SSE and keeps 15s polling silently
      watchSpy.mockClear()
      listSpy.mockClear()
      watchSpy.mockRejectedValue(new contracts.KivioLinkHttpError({ status: 404, message: 'Not Found' }))
      listSpy.mockResolvedValue([host('mac')])
      await registry.setCloudSession(account('legacy-user'))
      await vi.advanceTimersByTimeAsync(0)
      expect(watchSpy).toHaveBeenCalledTimes(1)
      expect(listSpy).toHaveBeenCalledTimes(1)
      await vi.advanceTimersByTimeAsync(15_000)
      expect(watchSpy).toHaveBeenCalledTimes(1)
      expect(listSpy).toHaveBeenCalledTimes(2)
    } finally {
      vi.useRealTimers()
    }
  })

  it('treats 200 OK text/html SPA fallback as unsupported SSE without reconnect loops and respects Retry-After on 429/503', async () => {
    vi.mocked(contracts.kivioLinkCloudApi.watchEnvironmentEvents).mockRestore()
    vi.useFakeTimers()
    const randomSpy = vi.spyOn(Math, 'random').mockReturnValue(0.5) // neutral 1.0x jitter
    try {
      await registry.start()
      const listSpy = vi.mocked(contracts.kivioLinkCloudApi.listEnvironments)
      listSpy.mockResolvedValue([host('mac')])

      // 1. 200 OK with Content-Type: text/html (SPA fallback) cancels body and marks SSE unsupported permanently
      let htmlCanceled = false
      const htmlBody = new ReadableStream<Uint8Array>({
        start(ctrl) {
          ctrl.enqueue(new TextEncoder().encode('<!doctype html><html></html>'))
        },
        cancel() {
          htmlCanceled = true
        },
      })
      const fetchSpy = vi.spyOn(globalThis, 'fetch').mockResolvedValueOnce(
        new Response(htmlBody, {
          status: 200,
          headers: { 'Content-Type': 'text/html; charset=utf-8' },
        }),
      )

      await registry.setCloudSession(account('spa-fallback-user'))
      await vi.advanceTimersByTimeAsync(0)
      expect(fetchSpy).toHaveBeenCalledTimes(1)
      expect(htmlCanceled).toBe(true)

      // No SSE reconnect attempts over 30s; standard 15s polling remains active
      await vi.advanceTimersByTimeAsync(30_000)
      expect(fetchSpy).toHaveBeenCalledTimes(1)
      expect(listSpy).toHaveBeenCalledTimes(3)

      // 2. 429 / 503 with Retry-After header delays SSE reconnect by at least Retry-After
      fetchSpy.mockClear()
      listSpy.mockClear()
      fetchSpy
        .mockResolvedValueOnce(
          new Response(JSON.stringify({ error: 'too_many_streams' }), {
            status: 429,
            headers: { 'Content-Type': 'application/json', 'Retry-After': '5' },
          }),
        )
        .mockResolvedValueOnce(
          new Response(JSON.stringify({ error: 'service_unavailable' }), {
            status: 503,
            headers: { 'Content-Type': 'application/json', 'Retry-After': '10' },
          }),
        )
        .mockImplementationOnce(
          (_url, init) =>
            new Promise((_resolve, reject) => {
              init?.signal?.addEventListener(
                'abort',
                () => reject(new DOMException('Aborted', 'AbortError')),
                { once: true },
              )
            }),
        )

      await registry.setCloudSession(account('retry-after-user'))
      await vi.advanceTimersByTimeAsync(0)
      expect(fetchSpy).toHaveBeenCalledTimes(1)

      // Default first backoff is 1s, but Retry-After: 5 must hold off reconnect until 5s
      await vi.advanceTimersByTimeAsync(4_900)
      expect(fetchSpy).toHaveBeenCalledTimes(1)
      await vi.advanceTimersByTimeAsync(200)
      expect(fetchSpy).toHaveBeenCalledTimes(2)

      // Second response returned 503 with Retry-After: 10 (exceeds 2s default second backoff)
      await vi.advanceTimersByTimeAsync(9_800)
      expect(fetchSpy).toHaveBeenCalledTimes(2)
      await vi.advanceTimersByTimeAsync(300)
      expect(fetchSpy).toHaveBeenCalledTimes(3)
    } finally {
      randomSpy.mockRestore()
      vi.useRealTimers()
    }
  })
})
