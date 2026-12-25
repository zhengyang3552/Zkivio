import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { __resetLazyLocalesForTest, ensureLocale, isLocaleLoaded } from '../components/i18n'
import { getSettingsSnapshotCached, saveSettingsSnapshotCached, updateSettingsCached } from '../api/settingsCache'
import { OnboardingShell } from './OnboardingShell'

vi.mock('../api/settingsCache', () => ({
  getSettingsSnapshotCached: vi.fn(),
  refreshSettingsSnapshot: vi.fn(),
  saveSettingsSnapshotCached: vi.fn(),
  subscribeSettingsSnapshot: vi.fn(() => () => {}),
  updateSettingsCached: vi.fn(),
}))

const load = vi.mocked(getSettingsSnapshotCached)
const saveSnapshot = vi.mocked(saveSettingsSnapshotCached)
const update = vi.mocked(updateSettingsCached)
const originalLanguage = Object.getOwnPropertyDescriptor(navigator, 'language')

function setNavigatorLanguage(lang: string) {
  Object.defineProperty(navigator, 'language', { configurable: true, value: lang })
}

beforeEach(() => {
  load.mockReset()
  saveSnapshot.mockReset()
  update.mockReset()
  localStorage.clear()
  setNavigatorLanguage('zh-CN')
  load.mockRejectedValue(new Error('load failed'))
  vi.spyOn(console, 'error').mockImplementation(() => {})
})

afterEach(() => {
  if (originalLanguage) Object.defineProperty(navigator, 'language', originalLanguage)
  vi.restoreAllMocks()
})

describe('OnboardingShell load failure', () => {
  it('only leaves after the narrow skipped write succeeds', async () => {
    const onSkip = vi.fn()
    const onSettingsChange = vi.fn()
    update.mockResolvedValue({} as never)
    render(<OnboardingShell onComplete={vi.fn()} onSkip={onSkip} onSettingsChange={onSettingsChange} />)
    fireEvent.click(await screen.findByRole('button', { name: '跳过引导' }))
    await waitFor(() => expect(onSkip).toHaveBeenCalledOnce())
    expect(onSettingsChange).toHaveBeenCalledOnce()
    expect(update).toHaveBeenCalledOnce()
    expect(load).toHaveBeenCalledOnce()
  })

  it('keeps the error visible and stays put when the skipped write fails', async () => {
    const onSkip = vi.fn()
    update.mockRejectedValue(new Error('save failed'))
    render(<OnboardingShell onComplete={vi.fn()} onSkip={onSkip} />)
    fireEvent.click(await screen.findByRole('button', { name: '跳过引导' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('save failed')
    expect(onSkip).not.toHaveBeenCalled()
  })

  it('uses English on the load-failure screen when navigator.language is English even before en locale loads', async () => {
    setNavigatorLanguage('en-US')
    __resetLazyLocalesForTest()
    expect(isLocaleLoaded('en')).toBe(false)
    try {
      render(<OnboardingShell onComplete={vi.fn()} onSkip={vi.fn()} />)
      expect(await screen.findByRole('button', { name: 'Skip setup' })).toBeInTheDocument()
      expect(screen.getByRole('button', { name: 'Retry' })).toBeInTheDocument()
      expect(isLocaleLoaded('en')).toBe(true)
    } finally {
      await ensureLocale('en')
    }
  })
})

describe('OnboardingShell appearance preview and atomic skip', () => {
  it('previews the chosen theme live and restores the saved theme when left unsaved', async () => {
    const { makeSettings } = await import('../settings/tabs/testFixtures')
    load.mockResolvedValue({ settings: makeSettings({ settingsLanguage: 'zh', themeColor: 'neutral' }), version: { epoch: 'test', revision: 1 } })
    const view = render(<OnboardingShell onComplete={vi.fn()} onSkip={vi.fn()} windowControls={<span data-testid="caption" />} />)
    expect(await screen.findByTestId('caption')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '开始配置' }))
    fireEvent.click(screen.getByRole('radio', { name: '北欧 Nord' }))
    expect(screen.getByRole('radio', { name: '北欧 Nord' })).toHaveAttribute('aria-checked', 'true')
    expect(document.documentElement.dataset.themeColor).toBe('nord')
    view.unmount()
    expect(document.documentElement.dataset.themeColor).toBe('neutral')
  })

  it('atomically sets onboardingStatus=skipped without submitting dirty draft and restores theme preview', async () => {
    const { makeSettings } = await import('../settings/tabs/testFixtures')
    const canonical = makeSettings({ settingsLanguage: 'zh', themeColor: 'neutral', chatHotkey: 'CommandOrControl+Shift+K' })
    load.mockResolvedValue({ settings: canonical, version: { epoch: 'test', revision: 1 } })
    saveSnapshot.mockRejectedValue(new Error('should not submit dirty draft'))
    update.mockImplementation(async (updater) => {
      const updated = updater(canonical)
      expect(updated.onboardingStatus).toBe('skipped')
      expect(updated.themeColor).toBe('neutral')
      expect(updated.chatHotkey).toBe('CommandOrControl+Shift+K')
      return updated
    })

    const onSkip = vi.fn()
    render(<OnboardingShell onComplete={vi.fn()} onSkip={onSkip} />)
    fireEvent.click(await screen.findByRole('button', { name: '开始配置' }))
    fireEvent.click(screen.getByRole('radio', { name: '北欧 Nord' }))
    expect(document.documentElement.dataset.themeColor).toBe('nord')

    fireEvent.click(screen.getByRole('button', { name: '跳过引导' }))
    const dialog = screen.getByRole('alertdialog')
    expect(dialog.tagName).toBe('DIALOG')
    fireEvent.click(screen.getByRole('button', { name: '仍要跳过' }))

    await waitFor(() => expect(onSkip).toHaveBeenCalledOnce())
    expect(update).toHaveBeenCalledOnce()
    expect(saveSnapshot).not.toHaveBeenCalled()
    expect(document.documentElement.dataset.themeColor).toBe('neutral')
  })

  it('loads the lazy English locale during onboarding startup without sticking in Chinese', async () => {
    const { makeSettings } = await import('../settings/tabs/testFixtures')
    load.mockResolvedValue({ settings: makeSettings({ settingsLanguage: 'en' }), version: { epoch: 'test', revision: 1 } })
    __resetLazyLocalesForTest()
    expect(isLocaleLoaded('en')).toBe(false)
    try {
      render(<OnboardingShell onComplete={vi.fn()} onSkip={vi.fn()} />)
      expect(await screen.findByRole('button', { name: 'Skip setup' })).toBeInTheDocument()
      expect(isLocaleLoaded('en')).toBe(true)
    } finally {
      await ensureLocale('en')
    }
  })
})
