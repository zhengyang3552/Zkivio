import { useState } from 'react'
import { act, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { api, type Settings } from '../api/tauri'
import { i18n } from '../components/i18n'
import { makeProvider, makeSettings } from '../settings/tabs/testFixtures'
import { ProviderSetupPanel } from './ProviderSetupPanel'
import { HotkeyStep } from './steps/HotkeyStep'
import { DoneStep } from './steps/DoneStep'
import { validateProviderStep } from './validation'

vi.mock('../api/tauri', async () => {
  const actual = await vi.importActual<typeof import('../api/tauri')>('../api/tauri')
  return { ...actual, api: {
    ...actual.api,
    providerOAuthChatGPTAccounts: vi.fn(),
    fetchModelCatalog: vi.fn(async () => ({ models: ['plan-model'], displayNames: { 'plan-model': 'Plan Model' }, capabilities: {} })),
    providerOAuthStart: vi.fn(async () => ({ loginId: 'login', userCode: '', verificationUrl: '', interval: 3, expiresAt: 1900000000 })),
    providerOAuthPoll: vi.fn(async () => ({ status: 'authorized', interval: 3, auth: { provider: 'chatgpt', credentialId: 'credential' } })),
    providerOAuthCancel: vi.fn(async () => {}),
    providerOAuthAccount: vi.fn(async () => ({ email: null, name: null, accountId: 'account' })),
    openExternal: vi.fn(async () => {}),
    testProviderConnection: vi.fn(async () => ({ success: true })),
  } }
})

afterEach(() => { vi.useRealTimers(); vi.clearAllMocks() })

describe('onboarding matches current capabilities', () => {
  it.each([[0], [0, 1]].map(disabledKeyIndices => ({ disabledKeyIndices })))(
    'tests the replacement key while preserving other key choices ($disabledKeyIndices)',
    async ({ disabledKeyIndices }) => {
      let latest = makeSettings({ providers: [makeProvider({
        apiKeys: ['sk-disabled', 'sk-backup'], disabledKeyIndices,
      })] })
      function Setup() {
        const [settings, setSettings] = useState(latest)
        return <ProviderSetupPanel t={i18n.zh} lang="zh" settings={settings} onChange={next => {
          setSettings(prev => {
            const resolved = typeof next === 'function' ? next(prev) : next
            latest = resolved
            return resolved
          })
        }} />
      }
      render(<Setup />)
      const test = screen.getByRole('button', { name: '测试连接' })
      expect(test).toBeDisabled()
      fireEvent.change(screen.getByPlaceholderText('sk-...'), { target: { value: 'sk-replacement' } })
      expect(test).toBeEnabled()
      expect(latest.providers[0].apiKeys).toEqual(['sk-replacement', 'sk-backup'])
      expect(latest.providers[0].disabledKeyIndices).toEqual(disabledKeyIndices.filter(index => index !== 0))
      await act(async () => { fireEvent.click(test) })
      expect(api.testProviderConnection).toHaveBeenCalledWith('p1', expect.objectContaining({
        apiKeys: ['sk-replacement'], disabledKeyIndices: [],
      }))
    },
  )

  it('authorizes an OAuth preset and tests with the unsaved credential reference', async () => {
    vi.useFakeTimers()
    vi.mocked(api.providerOAuthChatGPTAccounts).mockResolvedValueOnce([]).mockResolvedValue([
      { credentialId: 'credential', clientId: 'client', subject: 'subject', email: 'person@example.test', connected: true, planEnabled: true },
    ])
    function Setup() {
      const [settings, setSettings] = useState(makeSettings())
      return <ProviderSetupPanel t={i18n.zh} lang="zh" settings={settings} onChange={setSettings} />
    }
    render(<Setup />)
    fireEvent.click(screen.getByRole('button', { name: 'ChatGPT 登录' }))
    await act(async () => {})
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '使用 ChatGPT 登录' })) })
    expect(api.openExternal).not.toHaveBeenCalled()
    expect(screen.getByText(/请在浏览器中完成 ChatGPT 授权/)).toBeInTheDocument()
    await act(async () => { await vi.advanceTimersByTimeAsync(3000) })
    expect(screen.getByText(/当前账号 · person@example.test/)).toBeInTheDocument()
    expect(api.fetchModelCatalog).toHaveBeenCalledWith(expect.any(String), expect.objectContaining({
      baseUrl: 'https://api.openai.com/v1', request: expect.objectContaining({ oauth: { provider: 'chatgpt', credentialId: 'credential' } }),
    }))
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '管理 ChatGPT 用量 ↗' })) })
    expect(api.openExternal).toHaveBeenCalledWith('https://chatgpt.com/settings/usage')
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '选择模型' })) })
    expect(within(screen.getByRole('dialog')).getByText('Plan Model')).toBeInTheDocument()
    fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: '添加 plan-model' }))
    fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: '关闭' }))
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '测试连接' })) })
    expect(api.testProviderConnection).toHaveBeenCalledWith(expect.any(String), expect.objectContaining({
      request: expect.objectContaining({ oauth: { provider: 'chatgpt', credentialId: 'credential' } }),
      apiFormat: 'openai_responses',
    }))
  })

  it('records the chat shortcut and keeps explicitly cleared shortcuts empty', () => {
    let latest: Settings = makeSettings({ closeChatHotkey: '' })
    function Setup() {
      const [settings, setSettings] = useState(latest)
      return <HotkeyStep t={i18n.zh} settings={settings} onChange={next => { latest = next; setSettings(next) }} />
    }
    render(<Setup />)
    const row = screen.getByText(i18n.zh.chatHotkeyLabel, { selector: '.onboarding-field-label' }).closest('.onboarding-form-row') as HTMLElement
    fireEvent.click(within(row).getByRole('button', { name: i18n.zh.hotkeyRecord }))
    fireEvent.keyDown(window, { key: 'u', code: 'KeyU', ctrlKey: true, shiftKey: true })
    expect(latest.chatHotkey).toBe('CommandOrControl+Shift+U')
    expect(latest.closeChatHotkey).toBe('')
    const closeField = screen.getByText(i18n.zh.closeChatHotkeyLabel, { selector: '.onboarding-field-label' }).closest('.onboarding-form-row') as HTMLElement
    expect(within(closeField).queryByRole('button', { name: i18n.zh.hotkeyClear })).not.toBeInTheDocument()
    fireEvent.click(within(row).getByRole('button', { name: i18n.zh.hotkeyClear }))
    expect(latest.chatHotkey).toBe('')
    expect(within(row).queryByRole('button', { name: i18n.zh.hotkeyClear })).not.toBeInTheDocument()
  })

  it('cancels recording on Escape without binding bare Esc to chat shortcuts', () => {
    let latest: Settings = makeSettings({
      chatHotkey: 'CommandOrControl+Shift+K',
      closeChatHotkey: 'CommandOrControl+Shift+W',
    })
    function Setup() {
      const [settings, setSettings] = useState(latest)
      return <HotkeyStep t={i18n.zh} settings={settings} onChange={next => { latest = next; setSettings(next) }} />
    }
    render(<Setup />)
    const chatRow = screen.getByText(i18n.zh.chatHotkeyLabel, { selector: '.onboarding-field-label' }).closest('.onboarding-form-row') as HTMLElement
    fireEvent.click(within(chatRow).getByRole('button', { name: i18n.zh.hotkeyRecord }))
    expect(within(chatRow).getByRole('button', { name: i18n.zh.hotkeyRecording })).toBeInTheDocument()
    fireEvent.keyDown(window, { key: 'Escape', code: 'Escape' })
    expect(latest.chatHotkey).toBe('CommandOrControl+Shift+K')
    expect(within(chatRow).getByRole('button', { name: i18n.zh.hotkeyRecord })).toBeInTheDocument()

    const closeRow = screen.getByText(i18n.zh.closeChatHotkeyLabel, { selector: '.onboarding-field-label' }).closest('.onboarding-form-row') as HTMLElement
    fireEvent.click(within(closeRow).getByRole('button', { name: i18n.zh.hotkeyRecord }))
    fireEvent.keyDown(window, { key: 'Escape', code: 'Escape' })
    expect(latest.closeChatHotkey).toBe('CommandOrControl+Shift+W')
    expect(within(closeRow).getByRole('button', { name: i18n.zh.hotkeyRecord })).toBeInTheDocument()
  })

  it('flags duplicate chat open/close hotkeys and ignores empty pairs', () => {
    const { rerender } = render(
      <HotkeyStep
        t={i18n.zh}
        settings={makeSettings({ chatHotkey: 'CommandOrControl+Shift+K', closeChatHotkey: 'CommandOrControl+Shift+K' })}
        onChange={vi.fn()}
      />,
    )
    const chatRow = screen.getByText(i18n.zh.chatHotkeyLabel, { selector: '.onboarding-field-label' }).closest('.onboarding-form-row') as HTMLElement
    const closeRow = screen.getByText(i18n.zh.closeChatHotkeyLabel, { selector: '.onboarding-field-label' }).closest('.onboarding-form-row') as HTMLElement
    expect(within(chatRow).getByText(i18n.zh.hotkeyConflictWith.replace('{partner}', i18n.zh.hotkeyScopeCloseChat))).toBeInTheDocument()
    expect(within(closeRow).getByText(i18n.zh.hotkeyConflictWith.replace('{partner}', i18n.zh.hotkeyScopeChat))).toBeInTheDocument()

    rerender(
      <HotkeyStep
        t={i18n.zh}
        settings={makeSettings({ chatHotkey: '', closeChatHotkey: '' })}
        onChange={vi.fn()}
      />,
    )
    expect(within(chatRow).queryByText(i18n.zh.hotkeyConflictWith.replace('{partner}', i18n.zh.hotkeyScopeCloseChat))).toBeNull()
    expect(within(closeRow).queryByText(i18n.zh.hotkeyConflictWith.replace('{partner}', i18n.zh.hotkeyScopeChat))).toBeNull()
  })

  it('rebinds defaultModels.chat automatically when replacing a removed model', async () => {
    vi.mocked(api.fetchModelCatalog).mockResolvedValueOnce({
      models: ['model-a', 'model-b'],
      displayNames: {},
      capabilities: {},
    })
    let latest: Settings = makeSettings({
      providers: [makeProvider({ availableModels: ['model-a', 'model-b'], enabledModels: ['model-a'] })],
      defaultModels: {
        ...makeSettings().defaultModels,
        chat: { providerId: 'p1', model: 'model-a' },
      },
      chatProviderId: 'p1',
      chatModel: 'model-a',
    })
    function Setup() {
      const [settings, setSettings] = useState(latest)
      return (
        <ProviderSetupPanel
          t={i18n.zh}
          lang="zh"
          settings={settings}
          onChange={next => {
            setSettings(prev => {
              const resolved = typeof next === 'function' ? next(prev) : next
              latest = resolved
              return resolved
            })
          }}
        />
      )
    }
    render(<Setup />)
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: /选择模型/ })) })
    const dialog = screen.getByRole('dialog')
    fireEvent.click(within(dialog).getByRole('button', { name: '移除 model-a' }))
    expect(latest.defaultModels.chat.model).toBe('')
    fireEvent.click(within(dialog).getByRole('button', { name: '添加 model-b' }))
    expect(latest.defaultModels.chat).toEqual({ providerId: 'p1', model: 'model-b' })
    expect(latest.chatProviderId).toBe('p1')
    expect(latest.chatModel).toBe('model-b')
    expect(validateProviderStep(latest).ok).toBe(true)
  })

  it('reports chat search as enabled even when Lens search is off', () => {
    const settings = makeSettings({ providers: [makeProvider()] })
    settings.lens.webSearch = { enabled: false, provider: 'tavily', tavilyApiKey: 'key', exaApiKey: '', maxResults: 5, searchDepth: 'basic' }
    render(<DoneStep t={i18n.zh} lang="zh" settings={settings} />)
    const summary = within(screen.getByText(i18n.zh.onboardingDoneSectionModels).closest('.ob-block') as HTMLElement)
    const chatRow = summary.getByText(`${i18n.zh.webSearchChatSection} · ${i18n.zh.onboardingDoneWebSearch}`).closest('.onboarding-summary-row') as HTMLElement
    expect(within(chatRow).getByText(i18n.zh.enabled)).toBeInTheDocument()
    expect(summary.queryByText(`${i18n.zh.webSearchLensSection} · ${i18n.zh.onboardingDoneWebSearch}`)).toBeNull()
  })

  it('matches test feedback by provider id across cloned provider objects and ignores stale test responses after switching providers', async () => {
    let resolveTest!: (res: { success: boolean; error?: string }) => void
    vi.mocked(api.testProviderConnection).mockImplementationOnce(
      () => new Promise((resolve) => { resolveTest = resolve }),
    )

    const p1 = makeProvider({ id: 'p1', name: 'Provider One', apiKeys: ['sk-one'] })
    const p2 = makeProvider({ id: 'p2', name: 'Provider Two', apiKeys: ['sk-two'] })
    function Setup() {
      const [settings, setSettings] = useState(makeSettings({ providers: [p1, p2] }))
      return (
        <>
          <button
            type="button"
            onClick={() => setSettings((prev) => ({
              ...prev,
              providers: prev.providers.map((item) => ({ ...item })),
            }))}
          >
            Clone providers
          </button>
          <ProviderSetupPanel t={i18n.zh} lang="zh" settings={settings} onChange={setSettings} />
        </>
      )
    }

    render(<Setup />)
    fireEvent.click(screen.getByRole('button', { name: '测试连接' }))
    // Switch to p2 while p1's test is still in flight
    fireEvent.click(screen.getByRole('button', { name: 'Provider Two' }))
    await act(async () => { resolveTest({ success: true }) })
    expect(screen.queryByText(i18n.zh.connectionOk)).toBeNull()

    // Now test p2, then clone providers (changing object references) — feedback must remain visible
    vi.mocked(api.testProviderConnection).mockResolvedValueOnce({ success: true })
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '测试连接' })) })
    expect(screen.getByText(i18n.zh.connectionOk)).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Clone providers' }))
    expect(screen.getByText(i18n.zh.connectionOk)).toBeInTheDocument()
  })
})
