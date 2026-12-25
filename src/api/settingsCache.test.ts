import { beforeEach, describe, expect, it, vi } from 'vitest'
import { selectEnvironmentView } from './environmentView'
import type { Settings, SettingsSnapshot, SettingsVersion } from './tauri'

const getSettingsMock = vi.fn()
const saveSettingsMock = vi.fn()
const importSettingsMock = vi.fn()
const setFavoriteModelsMock = vi.fn()
const setTranslateCardSizeMock = vi.fn()
const onKivioSettingsChangedMock = vi.fn()

vi.mock('./tauri', () => ({
  api: {
    getSettings: (...args: unknown[]) => getSettingsMock(...args),
    saveSettings: (...args: unknown[]) => saveSettingsMock(...args),
    importSettings: (...args: unknown[]) => importSettingsMock(...args),
    setFavoriteModels: (...args: unknown[]) => setFavoriteModelsMock(...args),
    setTranslateCardSize: (...args: unknown[]) => setTranslateCardSizeMock(...args),
    onKivioSettingsChanged: (...args: unknown[]) => onKivioSettingsChangedMock(...args),
  },
  isSettingsVersionConflict: (error: unknown) => (
    typeof error === 'object'
    && error !== null
    && (error as { code?: unknown }).code === 'versionConflict'
  ),
}))

import { bindDesktopPreferences } from './clientPreferences'
import {
  __resetSettingsCacheForTest,
  getSettingsCached,
  getSettingsSnapshotCached,
  importSettingsCached,
  peekSettings,
  peekSettingsSnapshot,
  refreshSettings,
  refreshSettingsSnapshot,
  saveSettingsCached,
  saveSettingsSnapshotCached,
  setFavoriteModelsCached,
  setTranslateCardSizeCached,
  startBackendSettingsSync,
  subscribeSettings,
  subscribeSettingsSnapshot,
  updateSettingsCached,
} from './settingsCache'

const settingsA = { theme: 'dark', providers: [], favoriteModels: [] } as unknown as Settings
const settingsB = { theme: 'light', providers: [], favoriteModels: [] } as unknown as Settings
const version = (revision: number, epoch = 'epoch-a'): SettingsVersion => ({ epoch, revision })
const snapshot = (settings: Settings, revision: number, epoch = 'epoch-a'): SettingsSnapshot => ({
  settings,
  version: version(revision, epoch),
})

beforeEach(() => {
  __resetSettingsCacheForTest()
  getSettingsMock.mockReset()
  saveSettingsMock.mockReset()
  importSettingsMock.mockReset()
  setFavoriteModelsMock.mockReset()
  setTranslateCardSizeMock.mockReset()
  onKivioSettingsChangedMock.mockReset()
})

describe('settingsCache versioned snapshots', () => {
  it('deduplicates the initial read and exposes Settings-only compatibility views', async () => {
    getSettingsMock.mockResolvedValue(snapshot(settingsA, 1))
    const [first, second] = await Promise.all([getSettingsCached(), getSettingsSnapshotCached()])
    expect(first).toBe(settingsA)
    expect(second).toEqual(snapshot(settingsA, 1))
    expect(peekSettings()).toBe(settingsA)
    expect(peekSettingsSnapshot()).toEqual(snapshot(settingsA, 1))
    expect(getSettingsMock).toHaveBeenCalledTimes(1)
  })

  it('does not let a late older read roll the cache back within one epoch', async () => {
    let finishOld: ((value: SettingsSnapshot) => void) | undefined
    getSettingsMock
      .mockImplementationOnce(() => new Promise<SettingsSnapshot>((resolve) => { finishOld = resolve }))
      .mockResolvedValueOnce(snapshot(settingsB, 2))
    const oldRead = getSettingsSnapshotCached()
    await expect(refreshSettingsSnapshot()).resolves.toEqual(snapshot(settingsB, 2))
    finishOld?.(snapshot(settingsA, 1))
    await expect(oldRead).resolves.toEqual(snapshot(settingsB, 2))
    expect(peekSettingsSnapshot()).toEqual(snapshot(settingsB, 2))
  })

  it('does not let a late save response roll back a newer canonical snapshot', async () => {
    getSettingsMock
      .mockResolvedValueOnce(snapshot(settingsA, 1))
      .mockResolvedValueOnce(snapshot(settingsB, 3))
    await getSettingsSnapshotCached()
    let finishSave: ((value: SettingsSnapshot) => void) | undefined
    saveSettingsMock.mockImplementationOnce(() => new Promise<SettingsSnapshot>((resolve) => { finishSave = resolve }))

    const saving = saveSettingsCached(settingsB, version(1))
    await refreshSettingsSnapshot()
    finishSave?.(snapshot(settingsA, 2))

    await expect(saving).resolves.toBe(settingsB)
    expect(peekSettingsSnapshot()).toEqual(snapshot(settingsB, 3))
  })

  it('uses request order to reject a late response from an earlier backend epoch', async () => {
    let finishOldEpoch: ((value: SettingsSnapshot) => void) | undefined
    getSettingsMock
      .mockImplementationOnce(() => new Promise<SettingsSnapshot>((resolve) => { finishOldEpoch = resolve }))
      .mockResolvedValueOnce(snapshot(settingsB, 1, 'epoch-b'))
    const oldRead = getSettingsSnapshotCached()
    await refreshSettingsSnapshot()
    finishOldEpoch?.(snapshot(settingsA, 99, 'epoch-a'))
    await expect(oldRead).resolves.toEqual(snapshot(settingsB, 1, 'epoch-b'))
    expect(peekSettingsSnapshot()?.version.epoch).toBe('epoch-b')
  })

  it('notifies both snapshot subscribers and Settings-only compatibility subscribers', async () => {
    getSettingsMock.mockResolvedValue(snapshot(settingsB, 2))
    const settingsListener = vi.fn()
    const snapshotListener = vi.fn()
    subscribeSettings(settingsListener)
    subscribeSettingsSnapshot(snapshotListener)
    await refreshSettingsSnapshot()
    expect(settingsListener).toHaveBeenCalledWith(settingsB)
    expect(snapshotListener).toHaveBeenCalledWith(snapshot(settingsB, 2))
  })

  it('passes the caller-provided version to full save and import instead of borrowing cache state', async () => {
    getSettingsMock.mockResolvedValue(snapshot(settingsA, 3))
    await getSettingsSnapshotCached()
    saveSettingsMock.mockResolvedValue(snapshot(settingsB, 4))
    importSettingsMock.mockResolvedValue(snapshot(settingsA, 5))
    const editedFrom = version(2)
    await expect(saveSettingsCached(settingsB, editedFrom)).resolves.toBe(settingsB)
    expect(saveSettingsMock).toHaveBeenCalledWith(settingsB, editedFrom)
    await expect(importSettingsCached('/tmp/x.json', version(4))).resolves.toBe(settingsA)
    expect(importSettingsMock).toHaveBeenCalledWith('/tmp/x.json', version(4))
  })

  it('does not mutate or notify the cache when a full save fails', async () => {
    getSettingsMock.mockResolvedValue(snapshot(settingsA, 1))
    await getSettingsSnapshotCached()
    const snapshotListener = vi.fn()
    subscribeSettingsSnapshot(snapshotListener)
    saveSettingsMock.mockRejectedValue(new Error('disk full'))
    await expect(saveSettingsCached(settingsB, version(1))).rejects.toThrow('disk full')
    expect(peekSettings()).toBe(settingsA)
    expect(snapshotListener).not.toHaveBeenCalled()
  })

  it('retries a pure mutation once from a fresh snapshot after a version conflict', async () => {
    const conflict = {
      code: 'versionConflict', message: 'stale', expectedVersion: version(1), actualVersion: version(2),
    }
    getSettingsMock
      .mockResolvedValueOnce(snapshot(settingsA, 1))
      .mockResolvedValueOnce(snapshot(settingsB, 2))
    saveSettingsMock
      .mockRejectedValueOnce(conflict)
      .mockResolvedValueOnce(snapshot({ ...settingsB, theme: 'dark' } as Settings, 3))
    const mutate = vi.fn((current: Settings) => ({ ...current, theme: 'dark' }) as Settings)
    const saved = await updateSettingsCached(mutate)
    expect(saved.theme).toBe('dark')
    expect(mutate).toHaveBeenCalledTimes(2)
    expect(saveSettingsMock).toHaveBeenNthCalledWith(1, { ...settingsA, theme: 'dark' }, version(1))
    expect(saveSettingsMock).toHaveBeenNthCalledWith(2, { ...settingsB, theme: 'dark' }, version(2))
  })

  it('bounds conflict retries and preserves the latest authoritative cache', async () => {
    const conflict = { code: 'versionConflict', message: 'stale' }
    getSettingsMock
      .mockResolvedValueOnce(snapshot(settingsA, 1))
      .mockResolvedValueOnce(snapshot(settingsB, 2))
    saveSettingsMock.mockRejectedValue(conflict)
    await expect(updateSettingsCached((current) => ({ ...current, theme: 'dark' }), { maxConflictRetries: 1 }))
      .rejects.toBe(conflict)
    expect(saveSettingsMock).toHaveBeenCalledTimes(2)
    expect(peekSettings()).toBe(settingsB)
  })

  it('accepts canonical snapshots returned by lightweight writes', async () => {
    getSettingsMock.mockResolvedValue(snapshot(settingsA, 1))
    await getSettingsSnapshotCached()
    const favoriteCanonical = { ...settingsB, favoriteModels: ['p:m', 'p:n'] } as Settings
    setFavoriteModelsMock.mockResolvedValue(snapshot(favoriteCanonical, 2))
    setTranslateCardSizeMock.mockResolvedValue(snapshot(settingsB, 3))
    await setFavoriteModelsCached([' p:m ', '', 'p:m', 'p:n'])
    expect(setFavoriteModelsMock).toHaveBeenCalledWith([' p:m ', '', 'p:m', 'p:n'])
    expect(peekSettings()).toBe(favoriteCanonical)
    await setTranslateCardSizeCached(999)
    expect(peekSettings()).toBe(settingsB)
    expect(peekSettingsSnapshot()?.version).toEqual(version(3))
  })

  it('leaves the cache unchanged when a lightweight write fails', async () => {
    getSettingsMock.mockResolvedValue(snapshot(settingsA, 1))
    await getSettingsSnapshotCached()
    setFavoriteModelsMock.mockRejectedValue(new Error('disk full'))
    await expect(setFavoriteModelsCached(['p:m'])).rejects.toThrow('disk full')
    expect(peekSettingsSnapshot()).toEqual(snapshot(settingsA, 1))
  })

  it('refreshes only for an ahead settings event and ignores an older event', async () => {
    let emit: ((event: { version: SettingsVersion }) => void) | undefined
    const unlisten = vi.fn()
    onKivioSettingsChangedMock.mockImplementation(async (listener) => { emit = listener; return unlisten })
    getSettingsMock.mockResolvedValueOnce(snapshot(settingsA, 2))
    await getSettingsSnapshotCached()
    const stop = await startBackendSettingsSync()
    emit?.({ version: version(1) })
    await Promise.resolve()
    expect(getSettingsMock).toHaveBeenCalledTimes(1)
    getSettingsMock.mockResolvedValueOnce(snapshot(settingsB, 3))
    emit?.({ version: version(3) })
    await vi.waitFor(() => expect(peekSettings()).toBe(settingsB))
    stop()
    expect(unlisten).toHaveBeenCalledOnce()
  })

  it('keeps the previous snapshot when a refresh fails and retries on the next call', async () => {
    getSettingsMock.mockResolvedValueOnce(snapshot(settingsA, 1))
    await getSettingsSnapshotCached()
    getSettingsMock.mockRejectedValueOnce(new Error('ipc down'))
    await expect(refreshSettings()).rejects.toThrow('ipc down')
    expect(peekSettings()).toBe(settingsA)
    getSettingsMock.mockResolvedValueOnce(snapshot(settingsB, 2))
    await expect(refreshSettings()).resolves.toBe(settingsB)
  })

  it('clears a failed cold-read flight so the next cached read can retry', async () => {
    getSettingsMock.mockRejectedValueOnce(new Error('ipc down'))
    await expect(getSettingsSnapshotCached()).rejects.toThrow('ipc down')
    expect(peekSettingsSnapshot()).toBeNull()
    getSettingsMock.mockResolvedValueOnce(snapshot(settingsA, 1))
    await expect(getSettingsCached()).resolves.toBe(settingsA)
    expect(getSettingsMock).toHaveBeenCalledTimes(2)
  })
})

it('shares a navigation refresh and rejects a late response from a replaced connection', async () => {
  selectEnvironmentView('win', false, {})
  try {
    let finish!: (value: SettingsSnapshot) => void
    getSettingsMock.mockImplementationOnce(() => new Promise(resolve => { finish = resolve }))
      .mockResolvedValueOnce(snapshot(settingsB, 1))
    const initial = refreshSettingsSnapshot()
    expect(getSettingsSnapshotCached()).toBe(initial)
    expect(getSettingsMock).toHaveBeenCalledTimes(1)
    selectEnvironmentView('win', false, {})
    expect(await getSettingsCached()).toBe(settingsB)
    finish(snapshot(settingsA, 90))
    await expect(initial).rejects.toMatchObject({ name: 'AbortError' })
    expect(peekSettings()).toBe(settingsB)
  } finally {
    selectEnvironmentView('', true)
  }
})

it('preserves baseline across same-environment route upgrade without false versionConflict or split two-phase saves, and reconciles in background', async () => {
  const remoteBase = {
    theme: 'dark', themeColor: 'remote', customThemes: [], translucentSidebar: false,
    settingsLanguage: 'en', uiFontFamily: 'remote', uiFontMono: 'remote', uiFontScale: 1,
    onboardingStatus: 'completed', autoCheckUpdate: false, seenReleaseHighlights: [],
    providers: [{ id: 'p-remote' }], chatModel: 'model-v1', favoriteModels: [],
    chat: { userAvatar: 'r', userDisplayName: 'r', systemPrompt: 'v1' },
  } as unknown as Settings
  let localState: SettingsSnapshot = {
    version: version(5, 'laptop'),
    settings: {
      ...remoteBase,
      theme: 'light', themeColor: 'laptop', uiFontScale: 1.1,
      chat: { userAvatar: 'l', userDisplayName: 'l', systemPrompt: 'local' },
    } as unknown as Settings,
  }
  const readLocal = vi.fn(async () => localState)
  const saveLocal = vi.fn(async (settings: Settings) => {
    localState = { settings, version: version(localState.version.revision + 1, 'laptop') }
    return localState
  })
  const unbind = bindDesktopPreferences(readLocal, saveLocal)
  try {
    selectEnvironmentView('studio', false, { conn: 1 })
    getSettingsMock.mockResolvedValueOnce(snapshot(remoteBase, 10, 'studio'))
    const loaded = await getSettingsSnapshotCached()
    expect(loaded.settings.theme).toBe('light')
    expect(loaded.settings.chatModel).toBe('model-v1')

    // Same-environment route upgrade (only readScope changes, view.revision unchanged):
    // cache must stay intact AND background reconciliation refreshes with newer host revision.
    getSettingsMock.mockResolvedValueOnce(snapshot(remoteBase, 10, 'studio'))
    selectEnvironmentView('studio', false, { conn: 2 })
    expect(peekSettingsSnapshot()).not.toBeNull()
    await vi.waitFor(() => expect(getSettingsMock).toHaveBeenCalledTimes(2))

    // Two-phase mixed save (both remote chatModel AND local theme) survives a route hot-switch
    // occurring mid-save between Phase 1 (remote host) and Phase 2 (local preferences)!
    let finishRemoteSave!: (value: SettingsSnapshot) => void
    saveSettingsMock.mockImplementationOnce(
      () => new Promise<SettingsSnapshot>((resolve) => { finishRemoteSave = resolve }),
    )
    getSettingsMock.mockResolvedValueOnce(snapshot(remoteBase, 10, 'studio'))

    const edited = {
      ...loaded.settings,
      chatModel: 'model-v2',
      theme: 'system',
    } as Settings
    const saving = saveSettingsSnapshotCached(edited, loaded.version)
    await vi.waitFor(() => expect(finishRemoteSave).toBeTypeOf('function'))

    // Route upgrades mid-save on the SAME environment!
    selectEnvironmentView('studio', false, { conn: 3 })
    finishRemoteSave(snapshot({ ...remoteBase, chatModel: 'model-v2' } as Settings, 11, 'studio'))

    const committed = await saving
    expect(saveSettingsMock).toHaveBeenCalledTimes(1)
    expect(saveLocal).toHaveBeenCalledTimes(1)
    expect(committed.settings.chatModel).toBe('model-v2')
    expect(committed.settings.theme).toBe('system')
    expect(committed.version.revision).toBe(11)

    // True environment switch (view.revision changes) MUST still clear cache & abort old version.
    selectEnvironmentView('other-host', false, { conn: 4 })
    expect(peekSettingsSnapshot()).toBeNull()
    await expect(saveSettingsSnapshotCached(committed.settings, committed.version))
      .rejects.toMatchObject({ name: 'AbortError' })
  } finally {
    unbind()
    selectEnvironmentView('', true)
  }
})

it('restores a live device settings snapshot immediately when returning A -> B -> A, notifies subscribers and reconciles in background', async () => {
  const studioSession = { conn: 'studio-live' }
  const otherSession = { conn: 'other-live' }
  const studioV1 = { ...settingsA, chatModel: 'studio-v1' } as Settings
  const otherV1 = { ...settingsB, chatModel: 'other-v1' } as Settings
  const studioV2 = { ...settingsA, chatModel: 'studio-v2' } as Settings
  const listener = vi.fn()
  const unsubscribe = subscribeSettings(listener)
  try {
    selectEnvironmentView('studio', false, studioSession)
    getSettingsMock.mockResolvedValueOnce(snapshot(studioV1, 1, 'studio'))
    const first = await getSettingsSnapshotCached()
    expect(first.settings.chatModel).toBe('studio-v1')

    // Switching to an unseen host clears the cache cleanly and loads the other host's settings.
    selectEnvironmentView('other', false, otherSession)
    expect(peekSettingsSnapshot()).toBeNull()
    getSettingsMock.mockResolvedValueOnce(snapshot(otherV1, 1, 'other'))
    await refreshSettingsSnapshot()
    expect(listener).toHaveBeenLastCalledWith(otherV1)

    // Returning to the still-live studio session restores the cached snapshot immediately,
    // notifies persistent subscribers even before/without a newer revision, and refreshes in background.
    getSettingsMock.mockResolvedValueOnce(snapshot(studioV2, 2, 'studio'))
    selectEnvironmentView('studio', false, studioSession)
    expect(peekSettings()?.chatModel).toBe('studio-v1')
    expect(listener).toHaveBeenLastCalledWith(studioV1)
    await vi.waitFor(() => expect(peekSettings()?.chatModel).toBe('studio-v2'))
    expect(listener).toHaveBeenLastCalledWith(studioV2)
  } finally {
    unsubscribe()
    selectEnvironmentView('', true)
  }
})
