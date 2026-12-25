import { act, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import App from './App'
import { bootMainApp } from './main'
import { __resetLazyLocalesForTest, ensureLocale, i18n } from './components/i18n'

const mocks = vi.hoisted(() => ({
  translate: vi.fn(),
  commit: vi.fn(),
  save: vi.fn(),
  close: vi.fn(),
  resolveLang: vi.fn(),
  isTauri: vi.fn(() => false),
  getWindowPreferences: vi.fn<() => Promise<Record<string, unknown>>>(async () => ({
    settingsLanguage: 'zh',
    translatorModel: 'test-model',
    targetLang: 'auto',
  })),
  onResized: vi.fn(),
  onMoved: vi.fn(),
  setZoom: vi.fn(async () => {}),
  isVisible: vi.fn(async () => true),
  isMinimized: vi.fn(async () => false),
  scaleFactor: vi.fn(async () => 1),
  innerSize: vi.fn(async () => ({ toLogical: () => ({ width: 1280, height: 800 }) })),
  outerPosition: vi.fn(async () => ({ toLogical: () => ({ x: 100, y: 100 }) })),
  startBackendSettingsSync: vi.fn<() => Promise<() => void>>(async () => () => {}),
  startModelDatabaseSync: vi.fn<() => Promise<() => void>>(async () => () => {}),
}))
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({
    onResized: mocks.onResized,
    onMoved: mocks.onMoved,
    isVisible: mocks.isVisible,
    isMinimized: mocks.isMinimized,
    scaleFactor: mocks.scaleFactor,
    innerSize: mocks.innerSize,
    outerPosition: mocks.outerPosition,
    unminimize: vi.fn(async () => {}),
    isMaximized: vi.fn(async () => false),
    setSize: vi.fn(async () => {}),
    setPosition: vi.fn(async () => {}),
    center: vi.fn(async () => {}),
  }),
  availableMonitors: vi.fn(async () => []),
  LogicalPosition: class { constructor(public x: number, public y: number) {} },
  LogicalSize: class { constructor(public width: number, public height: number) {} },
}))
vi.mock('@tauri-apps/api/webview', () => ({
  getCurrentWebview: () => ({ setZoom: mocks.setZoom }),
}))
vi.mock('./api/environmentIpc', () => ({
  listen: vi.fn(async () => () => {}),
}))
vi.mock('./api/tauri', () => ({
  isTauriRuntime: () => mocks.isTauri(),
  api: {
    translateText: mocks.translate,
    commitTranslation: mocks.commit,
    resizeWindow: vi.fn(),
    focusWindow: vi.fn(),
    showWindow: vi.fn(),
    closeTranslatorWindow: mocks.close,
    resolveTranslationTargetLang: mocks.resolveLang,
    rememberChatLastRoute: vi.fn(async () => {}),
  },
}))
vi.mock('./api/settingsCache', () => ({
  getWindowPreferences: () => mocks.getWindowPreferences(),
  updateSettingsCached: mocks.save,
  subscribeSettings: () => () => {},
  startBackendSettingsSync: () => mocks.startBackendSettingsSync(),
}))
vi.mock('./data/modelDatabaseSync', () => ({
  startModelDatabaseSync: () => mocks.startModelDatabaseSync(),
}))
vi.mock('./theme/theme', () => ({ applyThemeSettings: vi.fn(), disposeTheme: vi.fn() }))
vi.mock('./chat/ChatWindowHost', () => ({ ChatWindowHost: ({ children }: { children?: React.ReactNode }) => <div>{children}</div> }))
vi.mock('./chat/Chat', () => ({ default: () => <div data-testid="chat-stub" /> }))

async function typeAndTranslate(text = '你好') {
  await act(async () => {})
  const input = screen.getByRole('textbox')
  fireEvent.change(input, { target: { value: text } })
  await act(async () => { await vi.advanceTimersByTimeAsync(600) })
  return input
}

function enter(input: HTMLElement) {
  fireEvent.keyDown(input, { key: 'Enter' })
}

describe('input translation', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    window.location.hash = '#translator'
    mocks.isTauri.mockReturnValue(false)
    mocks.getWindowPreferences.mockReset().mockResolvedValue({
      settingsLanguage: 'zh',
      translatorModel: 'test-model',
      targetLang: 'auto',
    })
    mocks.translate.mockReset().mockResolvedValue('Hello')
    mocks.commit.mockReset().mockResolvedValue(undefined)
    mocks.close.mockReset().mockResolvedValue(undefined)
    mocks.resolveLang.mockReset().mockResolvedValue('en')
    mocks.save.mockReset().mockImplementation(async mutate => mutate({ targetLang: 'auto' }))
    vi.spyOn(console, 'error').mockImplementation(() => {})
  })
  afterEach(() => { vi.useRealTimers(); vi.restoreAllMocks() })

  it('shows the automatic target, saves a manual choice and translates the current input again', async () => {
    render(<App />)
    await typeAndTranslate()
    expect(screen.getByRole('button', { name: i18n.zh.targetLang })).toHaveTextContent(i18n.zh.langEn)
    fireEvent.click(screen.getByRole('button', { name: i18n.zh.targetLang }))
    await act(async () => { fireEvent.click(screen.getByRole('option', { name: i18n.zh.langJa })) })
    expect(screen.getByRole('button', { name: i18n.zh.targetLang })).toHaveTextContent(i18n.zh.langJa)
    expect(screen.queryByText('Hello')).not.toBeInTheDocument()
    await act(async () => { await vi.advanceTimersByTimeAsync(600) })
    expect(screen.getByText('Hello')).toBeInTheDocument()
    expect(mocks.translate).toHaveBeenCalledTimes(2)
  })

  it('keeps the saved language and shows an error when a new choice cannot be saved', async () => {
    mocks.save.mockRejectedValueOnce(new Error('Settings unavailable'))
    render(<App />)
    await typeAndTranslate()
    fireEvent.click(screen.getByRole('button', { name: i18n.zh.targetLang }))
    await act(async () => { fireEvent.click(screen.getByRole('option', { name: i18n.zh.langJa })) })
    expect(screen.getByRole('alert')).toHaveTextContent('Settings unavailable')
    expect(screen.getByRole('button', { name: i18n.zh.targetLang })).toHaveTextContent(i18n.zh.langEn)
  })

  it('uses Escape to dismiss the language menu before closing the translator', async () => {
    render(<App />)
    await act(async () => {})
    fireEvent.click(screen.getByRole('button', { name: i18n.zh.targetLang }))
    await act(async () => { fireEvent.keyDown(document, { key: 'Escape' }) })
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument()
    expect(mocks.close).not.toHaveBeenCalled()
    await act(async () => { fireEvent.keyDown(document, { key: 'Escape' }) })
    expect(mocks.close).toHaveBeenCalledTimes(1)
  })

  it('shows a translation error without allowing it to be committed, and recovers on new input', async () => {
    mocks.translate.mockRejectedValueOnce(new Error('Network unavailable'))
    render(<App />)
    const input = await typeAndTranslate()
    expect(screen.getByText('Network unavailable')).toBeInTheDocument()
    await act(async () => { enter(input) })
    expect(mocks.commit).not.toHaveBeenCalled()
    await typeAndTranslate('您好')
    await act(async () => { enter(input) })
    expect(mocks.commit).toHaveBeenCalledWith('Hello')
  })

  it('allows Shift+Enter for a new line and prevents bare Enter from adding one while waiting', async () => {
    render(<App />)
    const input = await typeAndTranslate('你好\n世界')
    expect(input).toHaveValue('你好\n世界')
    expect(fireEvent.keyDown(input, { key: 'Enter', shiftKey: true })).toBe(true)
    expect(mocks.commit).not.toHaveBeenCalled()
    fireEvent.change(input, { target: { value: '新的文字' } })
    expect(fireEvent.keyDown(input, { key: 'Enter' })).toBe(false)
    expect(mocks.commit).not.toHaveBeenCalled()
  })

  it('commits only once while submission is pending', async () => {
    let finish!: () => void
    mocks.commit.mockImplementation(() => new Promise<void>(resolve => { finish = resolve }))
    render(<App />)
    const input = await typeAndTranslate()
    await act(async () => { enter(input); enter(input) })
    expect(mocks.commit).toHaveBeenCalledTimes(1)
    await act(async () => { finish() })
    expect(input).toHaveValue('')
  })

  it('keeps the translation and input available for retry after submission fails', async () => {
    mocks.commit.mockRejectedValueOnce(new Error('Clipboard unavailable'))
    render(<App />)
    const input = await typeAndTranslate()
    await act(async () => { enter(input) })
    expect(screen.getByRole('alert')).toHaveTextContent('Clipboard unavailable')
    expect(input).toHaveValue('你好')
    expect(screen.getByText('Hello')).toBeInTheDocument()
    await act(async () => { enter(input) })
    expect(mocks.commit).toHaveBeenCalledTimes(2)
    expect(input).toHaveValue('')
  })

  it('discards late translations after the input changes and respects IME confirmation', async () => {
    let finish!: (text: string) => void
    mocks.translate.mockImplementationOnce(() => new Promise<string>(resolve => { finish = resolve }))
    render(<App />)
    const input = await typeAndTranslate()
    fireEvent.change(input, { target: { value: '您好' } })
    await act(async () => { finish('Old translation') })
    expect(screen.queryByText('Old translation')).not.toBeInTheDocument()
    await act(async () => { await vi.advanceTimersByTimeAsync(600) })
    fireEvent.keyDown(input, { key: 'Enter', isComposing: true })
    expect(mocks.commit).not.toHaveBeenCalled()
    await act(async () => { enter(input) })
    expect(mocks.commit).toHaveBeenCalledWith('Hello')
  })
})

describe('App font sanitization (#8)', () => {
  beforeEach(() => {
    window.location.hash = '#chat'
    mocks.isTauri.mockReturnValue(false)
    document.documentElement.style.removeProperty('--chat-font-sans-custom')
    document.documentElement.style.removeProperty('--font-mono')
    vi.spyOn(console, 'error').mockImplementation(() => {})
  })

  afterEach(() => {
    document.documentElement.style.removeProperty('--chat-font-sans-custom')
    document.documentElement.style.removeProperty('--font-mono')
    vi.restoreAllMocks()
  })

  it('sanitizes quotes, CSS/HTML breakout chars, control chars, and formats comma-separated families', async () => {
    mocks.getWindowPreferences.mockResolvedValue({
      settingsLanguage: 'zh',
      translucentSidebar: false,
      uiFontScale: 1,
      uiFontFamily: '  "Inter"  , \'PingFang SC\', sans-serif',
      uiFontMono: 'JetBrains Mono"; } body { background: red } </style><script>alert(1)</script>\n/*x*/, monospace',
    })

    render(<App />)
    await act(async () => {})

    const sans = document.documentElement.style.getPropertyValue('--chat-font-sans-custom')
    const mono = document.documentElement.style.getPropertyValue('--font-mono')
    expect(sans).toBe('"Inter", "PingFang SC", sans-serif, var(--chat-font-sans-default)')
    expect(mono).not.toMatch(/[;{}\n\r\0<>\\]|<\/|\/\*|\*\//)
    expect(mono).toContain(', monospace, ui-monospace')
    // Only balanced quotes around the first family and fallback "SF Mono", never stray injection quotes.
    const prefix = mono.slice(0, mono.indexOf(', monospace'))
    expect(prefix.startsWith('"') && prefix.endsWith('"')).toBe(true)
    expect(prefix.slice(1, -1)).not.toContain('"')
  })

  it('applies sanitized uiFontFamily and uiFontMono to CSS custom properties in chat windows', async () => {
    mocks.getWindowPreferences.mockResolvedValue({
      settingsLanguage: 'zh',
      translucentSidebar: false,
      uiFontScale: 1,
      uiFontFamily: '"PingFang SC", Inter"; } </style>, sans-serif',
      uiFontMono: 'Fira Code\n;background:red, monospace',
    })

    render(<App />)
    await act(async () => {})

    const sans = document.documentElement.style.getPropertyValue('--chat-font-sans-custom')
    const mono = document.documentElement.style.getPropertyValue('--font-mono')
    expect(sans).toContain('"PingFang SC"')
    expect(sans).toContain('sans-serif, var(--chat-font-sans-default)')
    expect(sans).not.toMatch(/[;{}\n\r<>]|<\//)
    expect(mono).toContain('monospace, ui-monospace')
    expect(mono).not.toMatch(/[;{}\n\r<>]|<\//)
  })

  it('falls back cleanly when font settings contain only stripped syntax characters', async () => {
    mocks.getWindowPreferences.mockResolvedValue({
      settingsLanguage: 'zh',
      translucentSidebar: false,
      uiFontFamily: '";{}\n\t<>\\',
      uiFontMono: '  """ ;;; {} ',
    })

    render(<App />)
    await act(async () => {})

    expect(document.documentElement.style.getPropertyValue('--chat-font-sans-custom')).toBe('')
    expect(document.documentElement.style.getPropertyValue('--font-mono')).toContain('ui-monospace')
  })
})

describe('App window geometry listener cleanup (#33)', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    window.location.hash = '#chat'
    mocks.isTauri.mockReturnValue(true)
    mocks.getWindowPreferences.mockResolvedValue({
      settingsLanguage: 'zh',
      translucentSidebar: false,
    })
    mocks.onResized.mockReset()
    mocks.onMoved.mockReset()
    vi.spyOn(console, 'error').mockImplementation(() => {})
  })

  afterEach(() => {
    vi.useRealTimers()
    vi.restoreAllMocks()
  })

  it('cleans up resizeHandler immediately when onMoved rejects', async () => {
    const unlistenResize = vi.fn()
    mocks.onResized.mockResolvedValue(unlistenResize)
    mocks.onMoved.mockRejectedValue(new Error('move listener failed'))

    const { unmount } = render(<App />)
    await act(async () => { await vi.advanceTimersByTimeAsync(10) })

    expect(unlistenResize).toHaveBeenCalledTimes(1)
    unmount()
    expect(unlistenResize).toHaveBeenCalledTimes(1)
  })

  it('cleans up both resizeHandler and late moveHandler when unmounted between awaits', async () => {
    const unlistenResize = vi.fn()
    const unlistenMove = vi.fn()
    let resolveMove!: (fn: () => void) => void
    mocks.onResized.mockResolvedValue(unlistenResize)
    mocks.onMoved.mockImplementation(() => new Promise<() => void>(resolve => { resolveMove = resolve }))

    const { unmount } = render(<App />)
    await act(async () => { await vi.advanceTimersByTimeAsync(10) })

    expect(mocks.onResized).toHaveBeenCalledTimes(1)
    expect(mocks.onMoved).toHaveBeenCalledTimes(1)

    unmount()
    expect(unlistenResize).toHaveBeenCalledTimes(1)

    await act(async () => { resolveMove(unlistenMove) })
    expect(unlistenMove).toHaveBeenCalledTimes(1)
    expect(unlistenResize).toHaveBeenCalledTimes(1)
  })

  it('cleans up late resizeHandler and skips onMoved when unmounted before onResized resolves', async () => {
    const unlistenResize = vi.fn()
    let resolveResize!: (fn: () => void) => void
    mocks.onResized.mockImplementation(() => new Promise<() => void>(resolve => { resolveResize = resolve }))

    const { unmount } = render(<App />)
    await act(async () => { await vi.advanceTimersByTimeAsync(10) })
    expect(mocks.onResized).toHaveBeenCalledTimes(1)

    unmount()
    await act(async () => { resolveResize(unlistenResize) })
    expect(unlistenResize).toHaveBeenCalledTimes(1)
    expect(mocks.onMoved).not.toHaveBeenCalled()
  })
})

describe('App lazy English locale loading', () => {
  afterEach(async () => {
    await ensureLocale('en')
    vi.restoreAllMocks()
  })

  it('awaits ensureLocale(en) before switching Translator UI to English', async () => {
    __resetLazyLocalesForTest()
    window.location.hash = '#translator'
    mocks.isTauri.mockReturnValue(false)
    mocks.getWindowPreferences.mockResolvedValue({
      settingsLanguage: 'en',
      translatorModel: 'test-model',
      targetLang: 'auto',
    })
    vi.spyOn(console, 'error').mockImplementation(() => {})

    render(<App />)
    await act(async () => {
      await Promise.resolve()
      await Promise.resolve()
    })

    expect(screen.getByText('Translation appears here')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: i18n.en.targetLang })).toBeInTheDocument()
  })
})

describe('bootMainApp teardown (#5 & #37)', () => {
  beforeEach(() => {
    mocks.startBackendSettingsSync.mockReset()
    mocks.startModelDatabaseSync.mockReset()
    vi.spyOn(console, 'error').mockImplementation(() => {})
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('returns an idempotent teardown stopping both settings sync and model database sync', async () => {
    const stopSettings = vi.fn()
    const stopModels = vi.fn()
    mocks.startBackendSettingsSync.mockResolvedValue(stopSettings)
    mocks.startModelDatabaseSync.mockResolvedValue(stopModels)

    const teardown = await bootMainApp({ loadModelDatabase: true })
    expect(stopSettings).not.toHaveBeenCalled()
    expect(stopModels).not.toHaveBeenCalled()

    teardown()
    teardown()
    expect(stopSettings).toHaveBeenCalledTimes(1)
    expect(stopModels).toHaveBeenCalledTimes(1)
  })

  it('skips model database sync for lightweight windows while still tearing down settings sync', async () => {
    window.location.hash = '#translator'
    const stopSettings = vi.fn()
    mocks.startBackendSettingsSync.mockResolvedValue(stopSettings)

    const teardown = await bootMainApp()
    expect(mocks.startModelDatabaseSync).not.toHaveBeenCalled()
    teardown()
    expect(stopSettings).toHaveBeenCalledTimes(1)
  })

  it('cleans up settings sync if model database sync rejects', async () => {
    const stopSettings = vi.fn()
    let resolveSettings!: (fn: () => void) => void
    mocks.startBackendSettingsSync.mockImplementation(
      () => new Promise<() => void>(resolve => { resolveSettings = resolve }),
    )
    mocks.startModelDatabaseSync.mockRejectedValue(new Error('catalog mismatch'))

    const bootPromise = bootMainApp({ loadModelDatabase: true })
    await Promise.resolve()
    resolveSettings(stopSettings)

    await expect(bootPromise).rejects.toThrow('catalog mismatch')
    expect(stopSettings).toHaveBeenCalledTimes(1)
  })
})
