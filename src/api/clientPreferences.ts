import type { Settings, SettingsSnapshot, SettingsVersion } from './tauri'
import { environmentView } from './environmentView'

// Only these presentation values can cross the boundary into a host's view.
// In particular, providers, credentials, model defaults and CLI configuration never do.
type Presentation = Pick<Settings, 'theme' | 'themeColor' | 'customThemes' | 'translucentSidebar'
  | 'uiFontScale' | 'uiFontFamily' | 'uiFontMono' | 'settingsLanguage' | 'onboardingStatus'
  | 'autoCheckUpdate' | 'seenReleaseHighlights' | 'sidebarExtensionShortcuts'> & { chat?: Pick<Settings['chat'], 'userDisplayName' | 'userAvatar'> }

export function clientPreferences(settings: Presentation) {
  const {
    theme, themeColor, customThemes, translucentSidebar, uiFontScale, uiFontFamily,
    uiFontMono, settingsLanguage, onboardingStatus, autoCheckUpdate, seenReleaseHighlights,
    sidebarExtensionShortcuts,
  } = settings
  return {
    theme, themeColor, customThemes, translucentSidebar, uiFontScale, uiFontFamily,
    uiFontMono, settingsLanguage, onboardingStatus, autoCheckUpdate, seenReleaseHighlights,
    sidebarExtensionShortcuts,
    chat: { userDisplayName: settings.chat?.userDisplayName, userAvatar: settings.chat?.userAvatar },
  }
}

type Preferences = ReturnType<typeof clientPreferences>
export type ClientSnapshot = { version: SettingsVersion; preferences: Preferences }
export type ViewVersion = SettingsVersion & { client?: SettingsVersion; viewRevision?: number }

export function withPreferences(settings: Settings, preferences: Preferences): Settings {
  return { ...settings, ...preferences, chat: { ...settings.chat, ...preferences.chat } }
}

export function sameVersion(a: SettingsVersion, b: SettingsVersion) {
  return a.epoch === b.epoch && a.revision === b.revision
}

export function settingsConflict(expectedVersion: SettingsVersion, actualVersion: SettingsVersion) {
  return { code: 'versionConflict', message: 'Settings changed', expectedVersion, actualVersion }
}

interface PreferencesStore {
  read(): Promise<ClientSnapshot>
  save(preferences: Preferences, version: SettingsVersion): Promise<ClientSnapshot>
}

let desktop: PreferencesStore | undefined
function selectClient({ settings, version }: SettingsSnapshot): ClientSnapshot {
  return { preferences: clientPreferences(settings), version }
}

// Use the primary device's existing settings file and CAS, including when it
// is owned by a separate local daemon. Retain only the presentation fields.
export function bindDesktopPreferences(
  read: () => Promise<SettingsSnapshot>,
  save: (settings: Settings, version: SettingsVersion) => Promise<SettingsSnapshot>,
) {
  const store: PreferencesStore = {
    read: async () => selectClient(await read()),
    async save(preferences, version) {
      const current = await read()
      if (!sameVersion(current.version, version)) throw settingsConflict(version, current.version)
      return selectClient(await save(withPreferences(current.settings, preferences), version))
    },
  }
  desktop = store
  return () => { if (desktop === store) desktop = undefined }
}

export const browserPreferencesKey = 'kivio.client.appearance.v1'
let memoryBrowserSnapshot: { revision: number; preferences: Preferences } | null = null

const browser: PreferencesStore = {
  async read() {
    let stored: { preferences?: Partial<Preferences>; revision?: number } | undefined
    let raw: string | null = null
    try {
      raw = localStorage.getItem(browserPreferencesKey)
    } catch {
      // Unavailable browser storage must not block project access.
    }
    if (raw) {
      try {
        const parsed: unknown = JSON.parse(raw)
        if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
          stored = parsed as { preferences?: Partial<Preferences>; revision?: number }
        } else {
          try {
            localStorage.removeItem(browserPreferencesKey)
          } catch {
            // Ignore cleanup failure in restricted storage modes.
          }
        }
      } catch {
        try {
          localStorage.removeItem(browserPreferencesKey)
        } catch {
          // Ignore cleanup failure in restricted storage modes.
        }
      }
    }
    const storedRevision = typeof stored?.revision === 'number' ? stored.revision : 0
    const useMemory =
      memoryBrowserSnapshot !== null &&
      (!stored || memoryBrowserSnapshot.revision > storedRevision)
    const source = useMemory ? memoryBrowserSnapshot! : stored
    const revision = useMemory ? memoryBrowserSnapshot!.revision : storedRevision
    const preferences = clientPreferences({
      theme: 'system', themeColor: 'neutral', translucentSidebar: false,
      settingsLanguage: navigator.language.startsWith('zh') ? 'zh' : 'en',
      onboardingStatus: 'skipped', ...source?.preferences,
    })
    return { preferences, version: { epoch: browserPreferencesKey, revision } }
  },
  async save(preferences, version) {
    const current = await this.read()
    if (!sameVersion(current.version, version)) throw settingsConflict(version, current.version)
    const revision = version.revision + 1
    try {
      localStorage.setItem(browserPreferencesKey, JSON.stringify({ revision, preferences }))
      memoryBrowserSnapshot = null
    } catch {
      // Safari private mode / quota errors degrade cleanly to in-memory state.
      memoryBrowserSnapshot = { revision, preferences }
    }
    return { preferences, version: { epoch: browserPreferencesKey, revision } }
  },
}

/** Test-only helper to clear in-memory browser preference fallback state. */
export function __resetBrowserPreferencesFallbackForTest(): void {
  memoryBrowserSnapshot = null
}

export function clientStore(): PreferencesStore | undefined {
  if (typeof document !== 'undefined' && document.documentElement.dataset.remoteWeb === '1') return browser
  return environmentView().primaryLocal ? undefined : desktop
}
