// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import { api, type Settings, type SettingsSnapshot } from './tauri'
import {
  __resetBrowserPreferencesFallbackForTest,
  bindDesktopPreferences,
  browserPreferencesKey,
} from './clientPreferences'
import { selectEnvironmentView } from './environmentView'
import {
  __resetSettingsCacheForTest, getSettingsSnapshotCached, getWindowPreferences, peekSettings,
  refreshSettings, saveSettingsSnapshotCached, setFavoriteModelsCached, updateSettingsCached,
} from './settingsCache'

function snapshot(local: boolean, revision: number): SettingsSnapshot {
  const id = local ? 'laptop' : 'studio'
  return {
    version: { epoch: id, revision },
    settings: {
      theme: local ? 'light' : 'dark', themeColor: id, customThemes: [], translucentSidebar: local,
      settingsLanguage: local ? 'zh' : 'en', uiFontFamily: id, uiFontMono: id, uiFontScale: local ? 1.1 : 0.8,
      onboardingStatus: local ? 'completed' : 'pending', autoCheckUpdate: local, seenReleaseHighlights: [id],
      sidebarExtensionShortcuts: local ? ['plugins', 'knowledge', 'media', 'notes'] : ['assistants'],
      providers: [{ id }], chatModel: id, favoriteModels: [],
      chat: { userAvatar: id, userDisplayName: id, systemPrompt: id, maxOutputTokens: 1024 },
    } as unknown as Settings,
  }
}

let unbind: (() => void) | undefined
afterEach(() => {
  unbind?.()
  unbind = undefined
  delete document.documentElement.dataset.remoteWeb
  localStorage.clear()
  __resetBrowserPreferencesFallbackForTest()
  selectEnvironmentView('', true)
  __resetSettingsCacheForTest()
  vi.restoreAllMocks()
})

function desktop() {
  let local = snapshot(true, 5)
  const read = vi.fn(async () => local)
  const write = vi.fn(async (settings: Settings) => {
    local = { settings, version: { epoch: 'laptop', revision: local.version.revision + 1 } }
    return local
  })
  unbind = bindDesktopPreferences(read, write)
  selectEnvironmentView('studio')
  const remote = snapshot(false, 12)
  vi.spyOn(api, 'getSettings').mockResolvedValue(remote)
  const save = vi.spyOn(api, 'saveSettings').mockImplementation(async settings => ({
    settings, version: { epoch: 'studio', revision: 13 },
  }))
  return { read, write, save, local, remote }
}

describe('client preferences across project navigation', () => {
  it('paints from the desktop before any remote request and keeps runtime settings on the project host', async () => {
    const { local, remote } = desktop()
    expect(await getWindowPreferences()).toMatchObject({ theme: 'light', uiFontScale: 1.1 })
    expect(api.getSettings).not.toHaveBeenCalled()
    const { settings } = await getSettingsSnapshotCached()
    expect(settings).toMatchObject({
      ...local.settings, providers: remote.settings.providers, chatModel: 'studio',
      chat: { ...local.settings.chat, systemPrompt: 'studio' },
    })
    vi.spyOn(api, 'setFavoriteModels').mockResolvedValue(snapshot(false, 13))
    await setFavoriteModelsCached(['x'])
    expect(peekSettings()?.themeColor).toBe('laptop')
  })

  it('saves appearance only on the primary device using its own version', async () => {
    const { write, save, local } = desktop()
    const settings = await updateSettingsCached(current => ({
      ...current, theme: 'dark', settingsLanguage: 'en', chat: { ...current.chat, userDisplayName: 'Me' },
    }))
    expect(settings.chat.systemPrompt).toBe('studio')
    expect(write).toHaveBeenCalledWith({
      ...local.settings, theme: 'dark', settingsLanguage: 'en', chat: { ...local.settings.chat, userDisplayName: 'Me' },
    }, local.version)
    expect(save).not.toHaveBeenCalled()
    expect((await getWindowPreferences()).theme).toBe('dark')
  })

  it('restores remote presentation fields before saving a remote model or prompt', async () => {
    const { write, save, remote } = desktop()
    const next = await updateSettingsCached(current => ({
      ...current, chatModel: 'new', chat: { ...current.chat, systemPrompt: 'changed' },
    }))
    expect(save).toHaveBeenCalledWith({
      ...remote.settings, chatModel: 'new', chat: { ...remote.settings.chat, systemPrompt: 'changed' },
    }, remote.version)
    expect(write).not.toHaveBeenCalled()
    expect(next).toMatchObject({ themeColor: 'laptop', chatModel: 'new', chat: { userAvatar: 'laptop' } })
  })

  it('partitions a mixed settings edit without copying credentials or presentation between hosts', async () => {
    const { write, save, local, remote } = desktop()
    const next = await updateSettingsCached(current => ({
      ...current, uiFontScale: 1.25, chatModel: 'new',
    }))
    expect(write).toHaveBeenCalledWith({ ...local.settings, uiFontScale: 1.25 }, local.version)
    expect(save).toHaveBeenCalledWith({ ...remote.settings, chatModel: 'new' }, remote.version)
    expect(next).toMatchObject({ uiFontScale: 1.25, chatModel: 'new', theme: 'light' })
  })

  it('rejects a stale editor after a local revision change or navigation, even when the host revision is unchanged', async () => {
    const { read, write, save } = desktop()
    const previous = await getSettingsSnapshotCached()
    const changed = snapshot(true, 6)
    changed.settings.theme = 'system'
    read.mockResolvedValue(changed)
    expect((await refreshSettings()).theme).toBe('system')
    await expect(saveSettingsSnapshotCached(previous.settings, previous.version)).rejects.toMatchObject({ code: 'versionConflict' })
    selectEnvironmentView('laptop', true)
    await expect(saveSettingsSnapshotCached(previous.settings, previous.version)).rejects.toMatchObject({ name: 'AbortError' })
    expect(write).not.toHaveBeenCalled()
    expect(save).not.toHaveBeenCalled()
  })

  it('keeps browser appearance across hosts without storing provider or prompt data', async () => {
    document.documentElement.dataset.remoteWeb = '1'
    selectEnvironmentView('studio')
    vi.spyOn(api, 'getSettings').mockResolvedValue(snapshot(false, 3))
    const save = vi.spyOn(api, 'saveSettings')
    await updateSettingsCached(current => ({ ...current, uiFontFamily: 'Local font', theme: 'light' }))
    selectEnvironmentView('server')
    const { settings } = await getSettingsSnapshotCached()
    expect(settings).toMatchObject({ uiFontFamily: 'Local font', theme: 'light' })
    expect(save).not.toHaveBeenCalled()
    expect(JSON.stringify(localStorage)).not.toMatch(/studio|providers|systemPrompt/)
  })

  it('degrades gracefully to in-memory browser preferences when localStorage.setItem or removeItem throws', async () => {
    document.documentElement.dataset.remoteWeb = '1'
    selectEnvironmentView('studio')
    vi.spyOn(api, 'getSettings').mockResolvedValue(snapshot(false, 3))
    vi.spyOn(api, 'saveSettings').mockImplementation(async settings => ({
      settings, version: { epoch: 'studio', revision: 4 },
    }))

    // Corrupt localStorage value with failing removeItem & setItem (e.g. Safari private mode / full quota)
    // must still read defaults cleanly and degrade saves to in-memory state.
    const removeSpy = vi.fn(() => {
      throw new DOMException('Blocked', 'SecurityError')
    })
    const setSpy = vi.fn(() => {
      throw new DOMException('Quota exceeded', 'QuotaExceededError')
    })
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => (key === browserPreferencesKey ? '{corrupt-json' : null),
      setItem: setSpy,
      removeItem: removeSpy,
      clear: vi.fn(),
      key: () => null,
      length: 1,
    })
    try {
      const saved1 = await updateSettingsCached(current => ({
        ...current, theme: 'light', uiFontScale: 1.2,
      }))
      expect(saved1.theme).toBe('light')
      expect(saved1.uiFontScale).toBe(1.2)
      expect(removeSpy).toHaveBeenCalledWith(browserPreferencesKey)
      expect(setSpy).toHaveBeenCalled()

      // Subsequent read and CAS save stay coherent via in-memory fallback without versionConflict.
      expect(await getWindowPreferences()).toMatchObject({ theme: 'light', uiFontScale: 1.2 })
      const saved2 = await updateSettingsCached(current => ({
        ...current, theme: 'dark',
      }))
      expect(saved2.theme).toBe('dark')
      expect(saved2.uiFontScale).toBe(1.2)
    } finally {
      vi.unstubAllGlobals()
    }
  })
})
