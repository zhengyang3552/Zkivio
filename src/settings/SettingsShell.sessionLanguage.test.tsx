import { createRef } from 'react'
import { act, fireEvent, render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { setEnvironmentCapabilities } from '../api/environmentView'
import type { SettingsSnapshot } from '../api/tauri'
import * as dialogQueue from '../components/dialogQueue'
import { __resetLazyLocalesForTest, ensureLocale, i18n, isLocaleLoaded } from '../components/i18n'
import { makeSettings } from './tabs/testFixtures'
import { SettingsShell, type SettingsShellHandle } from './SettingsShell'

const canonical: SettingsSnapshot = {
  settings: makeSettings({ settingsLanguage: 'zh', chat: { defaultLanguage: 'zh' } as never }),
  version: { epoch: 'test', revision: 1 },
}
const pendingSave = new Promise<SettingsSnapshot>(() => {})
let snapshotListener: ((snap: SettingsSnapshot) => void) | null = null

vi.mock('../api/settingsCache', () => ({
  peekSettingsSnapshot: () => canonical,
  getSettingsSnapshotCached: async () => canonical,
  refreshSettingsSnapshot: async () => canonical,
  saveSettingsSnapshotCached: () => pendingSave,
  subscribeSettingsSnapshot: (listener: (snap: SettingsSnapshot) => void) => {
    snapshotListener = listener
    return () => { if (snapshotListener === listener) snapshotListener = null }
  },
  importSettingsSnapshotCached: async () => canonical,
  updateSettingsCached: vi.fn(),
}))

vi.mock('../api/tauri', async (importOriginal) => {
  const original = await importOriginal<typeof import('../api/tauri')>()
  return {
    ...original,
    api: {
      ...original.api,
      getAppVersion: async () => 'test',
      getDefaultPromptTemplates: async () => ({}),
      listSystemFonts: async () => [],
      getPermissionStatus: async () => ({ platform: 'windows', accessibility: true, screenRecording: true }),
      onHotkeyWarning: async () => () => {},
      onUpdateAvailable: async () => () => {},
      onReplaceTranslationPackProgress: async () => () => {},
    },
  }
})

describe('SettingsShell session center language slot', () => {
  afterEach(() => {
    vi.restoreAllMocks()
    setEnvironmentCapabilities({ sessionTier: 'local_admin', hostPhysicalTools: true })
  })

  it('hides local-physical and local-admin tabs when viewing a remote DPoP host while keeping hooks and IM accessible', async () => {
    setEnvironmentCapabilities({ sessionTier: 'owner_full_device', hostPhysicalTools: false })
    render(
      <SettingsShell
        variant="embedded"
        onClose={vi.fn()}
        onSettingsChange={vi.fn()}
        renderReleaseNotes={() => null}
      />,
    )
    expect(await screen.findByRole('button', { name: i18n.zh.tabHooks })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: i18n.zh.chatNavIm })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: i18n.zh.tabHotkeys })).toBeNull()
    expect(screen.queryByRole('button', { name: i18n.zh.tabTranslation })).toBeNull()
    expect(screen.queryByRole('button', { name: i18n.zh.lensTabLabel })).toBeNull()
    expect(screen.queryByRole('button', { name: '备份与同步' })).toBeNull()
  })

  it('omits retired connector and moved Plugins tab from Settings navigation', async () => {
    render(
      <SettingsShell
        variant="embedded"
        onClose={vi.fn()}
        onSettingsChange={vi.fn()}
        renderReleaseNotes={() => null}
      />,
    )
    expect(await screen.findByRole('button', { name: i18n.zh.tabSessions })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '连接器' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: i18n.zh.chatNavPlugins })).not.toBeInTheDocument()
  })

  it('includes the Assistants settings tab and customizes sidebar extension shortcuts under General -> Other', async () => {
    const user = userEvent.setup()
    const renderAssistantCenter = (lang: 'zh' | 'en') => <p data-testid="assistant-center-slot">{lang}</p>
    render(
      <SettingsShell
        variant="embedded"
        onClose={vi.fn()}
        onSettingsChange={vi.fn()}
        renderAssistantCenter={renderAssistantCenter}
        renderReleaseNotes={() => null}
      />,
    )

    const pluginsCheckbox = await screen.findByRole('checkbox', { name: i18n.zh.chatNavPlugins })
    const assistantsCheckbox = screen.getByRole('checkbox', { name: i18n.zh.chatNavAssistants })
    expect(pluginsCheckbox).toBeChecked()
    expect(assistantsCheckbox).not.toBeChecked()
    expect(screen.queryByRole('button', { name: '恢复默认' })).toBeNull()

    await user.click(assistantsCheckbox)
    expect(assistantsCheckbox).toBeChecked()
    expect(screen.getByRole('button', { name: '恢复默认' })).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: '上移 助手' }))
    await user.click(screen.getByRole('button', { name: '恢复默认' }))
    expect(screen.getByRole('checkbox', { name: i18n.zh.chatNavAssistants })).not.toBeChecked()
    expect(screen.queryByRole('button', { name: '恢复默认' })).toBeNull()

    const assistantsTab = screen.getByRole('button', { name: i18n.zh.chatNavAssistants })
    await user.click(assistantsTab)
    expect(screen.getByTestId('assistant-center-slot')).toHaveTextContent('zh')
  })

  it('renders the unsaved language draft before the canonical snapshot changes', async () => {
    const user = userEvent.setup()
    const onClose = vi.fn()
    const renderSessionCenter = (lang: 'zh' | 'en') => <p data-testid="session-language">{lang}</p>
    render(
      <SettingsShell
        variant="embedded"
        onClose={onClose}
        onSettingsChange={vi.fn()}
        renderSessionCenter={renderSessionCenter}
        renderReleaseNotes={() => null}
      />,
    )

    await user.click(await screen.findByRole('button', { name: i18n.zh.language }))
    await user.click(screen.getByRole('option', { name: 'English' }))
    await user.click(screen.getByRole('button', { name: i18n.en.tabSessions }))

    expect(screen.getByTestId('session-language')).toHaveTextContent('en')
    expect(canonical.settings.settingsLanguage).toBe('zh')
    await user.keyboard('{Escape}')
    expect(onClose).not.toHaveBeenCalled()
    expect(screen.getByTestId('session-language')).toHaveTextContent('en')
  })

  it('switches tabs directly without section entrance animation classes', async () => {
    const user = userEvent.setup()
    const { container } = render(
      <SettingsShell variant="embedded" onClose={vi.fn()} onSettingsChange={vi.fn()} renderReleaseNotes={() => null} />,
    )
    await screen.findByRole('button', { name: i18n.zh.tabSessions })
    expect(container.querySelector('.settings-section-enter')).toBeNull()
    expect(container.querySelector('.settings-section-title-enter')).toBeNull()

    await user.click(screen.getByRole('button', { name: i18n.zh.tabSessions }))
    expect(container.querySelector('.settings-section-enter')).toBeNull()
    expect(container.querySelector('.settings-section-title-enter')).toBeNull()
  })

  it('closes only an open Select menu on Escape without closing the settings shell', async () => {
    const user = userEvent.setup()
    const onClose = vi.fn()
    render(
      <SettingsShell variant="embedded" onClose={onClose} onSettingsChange={vi.fn()} renderReleaseNotes={() => null} />,
    )

    const langButton = await screen.findByRole('button', { name: i18n.zh.language })
    await user.click(langButton)
    expect(screen.getByRole('listbox')).toBeInTheDocument()

    await user.keyboard('{Escape}')
    expect(onClose).not.toHaveBeenCalled()
    expect(screen.queryByRole('option', { name: 'English' })).toBeNull()
  })

  it('ignores Escape and Ctrl+S when hidden in keep-alive (active=false)', async () => {
    const onClose = vi.fn()
    render(
      <SettingsShell
        variant="embedded"
        active={false}
        onClose={onClose}
        onSettingsChange={vi.fn()}
        renderReleaseNotes={() => null}
      />,
    )
    await screen.findByRole('button', { name: i18n.zh.tabSessions })

    const esc = new KeyboardEvent('keydown', { key: 'Escape', cancelable: true })
    window.dispatchEvent(esc)
    const save = new KeyboardEvent('keydown', { key: 's', ctrlKey: true, cancelable: true })
    window.dispatchEvent(save)

    expect(onClose).not.toHaveBeenCalled()
    expect(save.defaultPrevented).toBe(false)
  })

  it('deduplicates concurrent requestClose calls and resolves false when theme discard is cancelled', async () => {
    const user = userEvent.setup()
    const onClose = vi.fn()
    const ref = createRef<SettingsShellHandle>()
    let resolveConfirm!: (approved: boolean) => void
    const confirmSpy = vi.spyOn(dialogQueue, 'confirmDialog').mockImplementation(
      () => new Promise<boolean>((resolve) => { resolveConfirm = resolve }),
    )

    render(
      <SettingsShell
        ref={ref}
        variant="embedded"
        initialTab="themes"
        onClose={onClose}
        onSettingsChange={vi.fn()}
        renderReleaseNotes={() => null}
      />,
    )
    const createThemeButton = await screen.findByRole('button', { name: /复制为自定义主题|Duplicate theme/i })
    await user.click(createThemeButton)

    let p1!: Promise<boolean>
    let p2!: Promise<boolean>
    act(() => {
      p1 = ref.current!.requestClose()
      p2 = ref.current!.requestClose()
    })
    expect(confirmSpy).toHaveBeenCalledTimes(1)

    await act(async () => {
      resolveConfirm(false)
      expect(await p1).toBe(false)
      expect(await p2).toBe(false)
    })
    expect(onClose).not.toHaveBeenCalled()

    // Confirming later closes and resolves true when no settings edits are pending.
    confirmSpy.mockResolvedValueOnce(true)
    await act(async () => {
      expect(await ref.current!.requestClose()).toBe(true)
    })
    expect(onClose).toHaveBeenCalledOnce()
    // Ensure fireEvent import is used or clean: check Escape when active after theme cleared
    fireEvent.keyDown(window, { key: 'Escape' })
  })

  it('renders conflict resolution buttons when a 3-way merge conflict occurs and unblocks close after adopting remote', async () => {
    const user = userEvent.setup()
    const onClose = vi.fn()
    render(
      <SettingsShell
        variant="embedded"
        onClose={onClose}
        onSettingsChange={vi.fn()}
        renderReleaseNotes={() => null}
      />,
    )

    // Edit uiFontScale locally on GeneralTab (default -> 16px)
    const fontInput = await screen.findByRole('spinbutton')
    fireEvent.change(fontInput, { target: { value: '16' } })
    fireEvent.blur(fontInput)

    // Simulate a conflicting remote snapshot on uiFontScale before local save completes
    act(() => {
      snapshotListener?.({
        settings: makeSettings({ settingsLanguage: 'zh', uiFontScale: 1.1, chat: { defaultLanguage: 'zh' } as never }),
        version: { epoch: 'test', revision: 2 },
      })
    })

    expect(screen.getByRole('alert')).toHaveTextContent(/uiFontScale/)
    const useLatest = screen.getByRole('button', { name: /Use latest settings|采用最新设置/ })
    expect(screen.getByRole('button', { name: /Overwrite with local|以当前修改覆盖/ })).toBeInTheDocument()

    await user.click(useLatest)
    expect(screen.queryByRole('button', { name: /Overwrite with local|以当前修改覆盖/ })).toBeNull()

    // Now Escape closes Settings cleanly without deadlock
    await user.keyboard('{Escape}')
    expect(onClose).toHaveBeenCalledOnce()
  })

  it('reactively switches SettingsShell to English when the lazy en locale is not yet loaded', async () => {
    const user = userEvent.setup()
    __resetLazyLocalesForTest()
    expect(isLocaleLoaded('en')).toBe(false)
    try {
      render(
        <SettingsShell
          variant="embedded"
          onClose={vi.fn()}
          onSettingsChange={vi.fn()}
          renderReleaseNotes={() => null}
        />,
      )
      await user.click(await screen.findByRole('button', { name: i18n.zh.language }))
      await user.click(screen.getByRole('option', { name: 'English' }))

      expect(await screen.findByRole('button', { name: 'General' })).toBeInTheDocument()
      expect(screen.getByRole('button', { name: 'Providers' })).toBeInTheDocument()
      expect(isLocaleLoaded('en')).toBe(true)
    } finally {
      await ensureLocale('en')
    }
  })
})
