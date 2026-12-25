import { useCallback, useRef, useState } from 'react'
import { act, render, renderHook, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import { api, type SettingsSnapshot } from '../api/tauri'
import * as dialogQueue from '../components/dialogQueue'
import type { SettingsShellHandle } from '../settings/public/shell'
import { chatApi } from './api'
import Chat from './Chat'
import { ChatCenterViewport } from './ChatCenterViewport'
import { useChatUpdateExperience } from './hooks/useChatUpdateExperience'
import { reset } from './streamingStore'
import type { Conversation } from './types'

vi.mock('@xterm/xterm', () => ({ Terminal: class {} }))
vi.mock('@xterm/addon-webgl', () => ({ WebglAddon: class {} }))
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onFocusChanged: async () => () => {} }) }))

const settingsSnapshot: SettingsSnapshot = {
  settings: {
    settingsLanguage: 'zh',
    theme: 'light',
    themeColor: 'neutral',
    translucentSidebar: false,
    autoCheckUpdate: false,
    onboardingStatus: 'completed',
    providers: [],
    defaultModels: { chat: { providerId: '', model: '' }, lens: { providerId: '', model: '' }, translator: { providerId: '', model: '' } },
    chat: { defaultLanguage: 'zh', maxOutputTokens: 4096 },
    chatTools: { nativeTools: { webSearch: false, workingDirectory: '' }, servers: [], hooks: [] },
    chatMemory: {},
    lens: { hotkey: '', enabled: false, defaultLanguage: 'zh', webSearch: {} },
    screenshotTranslation: { hotkey: '', textHotkey: '', enabled: false },
    screenshotAnnotate: { hotkey: '', enabled: false },
    hotkey: '',
    chatHotkey: '',
    closeChatHotkey: '',
  } as unknown as SettingsSnapshot['settings'],
  version: { epoch: 'test', revision: 1 },
}

vi.mock('../api/settingsCache', async (original) => ({
  ...await original<typeof import('../api/settingsCache')>(),
  peekSettingsSnapshot: () => settingsSnapshot,
  getSettingsCached: async () => settingsSnapshot.settings,
  getSettingsSnapshotCached: async () => settingsSnapshot,
  refreshSettingsSnapshot: async () => settingsSnapshot,
  saveSettingsSnapshotCached: async () => settingsSnapshot,
  subscribeSettingsSnapshot: () => () => {},
  subscribeSettings: () => () => {},
}))

let notesCenterRenders = 0
vi.mock('./notes/NotesCenter', () => ({
  NotesCenter: () => {
    notesCenterRenders += 1
    return <div data-testid="mock-notes-center">notes</div>
  },
}))

vi.mock('./scheduledTasks/TasksCenter', () => ({
  TasksCenter: () => <div data-testid="mock-tasks-center">tasks</div>,
}))

beforeAll(() => {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList
  Range.prototype.getBoundingClientRect = () => new DOMRect()
})

afterEach(() => {
  act(() => reset())
  vi.restoreAllMocks()
  window.localStorage.clear()
})

function stubChatApis() {
  const listeners: Record<string, ((payload: unknown) => void) | undefined> = {}
  for (const key of Object.keys(api) as Array<keyof typeof api>) {
    if (key.startsWith('on') && typeof api[key] === 'function') {
      vi.spyOn(api, key).mockImplementation(((cb?: (payload: unknown) => void) => {
        listeners[key] = cb
        return Promise.resolve(() => {
          if (listeners[key] === cb) delete listeners[key]
        })
      }) as never)
    }
  }
  vi.spyOn(api, 'scheduledTasksSnapshot').mockResolvedValue({ tasks: [], liveRuns: [] })
  vi.spyOn(api, 'getAppVersion').mockResolvedValue('4.0.9')
  vi.spyOn(api, 'getDefaultPromptTemplates').mockResolvedValue({} as never)
  vi.spyOn(api, 'listSystemFonts').mockResolvedValue([])
  vi.spyOn(api, 'getPermissionStatus').mockResolvedValue({ platform: 'windows', accessibility: true, screenRecording: true } as never)
  const conv: Conversation = {
    id: 'conv-1',
    revision: 1,
    title: 'Conv One',
    provider_id: '',
    model: '',
    created_at: 1,
    updated_at: 1,
    history_start: 0,
    history_source: '1',
    history_total: 1,
    messages: [{ id: 'm1', role: 'user', content: 'hello world', timestamp: 1 }],
  }
  vi.spyOn(chatApi, 'getConversations').mockResolvedValue([{
    id: conv.id, title: conv.title, preview: 'hello', provider_id: '', model: '', message_count: 1, created_at: 1, updated_at: 1,
  }])
  vi.spyOn(chatApi, 'getProjects').mockResolvedValue([])
  vi.spyOn(chatApi, 'getSets').mockResolvedValue([])
  vi.spyOn(chatApi, 'getAssistants').mockResolvedValue([])
  vi.spyOn(chatApi, 'getConversationPins').mockResolvedValue({})
  vi.spyOn(chatApi, 'getConversationWindow').mockResolvedValue(conv)
  vi.spyOn(chatApi, 'getConversation').mockResolvedValue(conv)
  vi.spyOn(chatApi, 'syncConversation').mockResolvedValue({ conversationRevision: 1 } as never)
  vi.spyOn(chatApi, 'getContextStats').mockResolvedValue({ contextState: {} } as never)
  vi.spyOn(chatApi, 'listConversationPopouts').mockResolvedValue([])
  return { listeners, conv }
}

describe('Chat shell memo stability & lifecycle regressions', () => {
  it('keeps useChatUpdateExperience return object and ChatCenterViewport memo stable across unrelated parent renders', async () => {
    stubChatApis()
    const onOpenSettingsTab = vi.fn()
    const { result, rerender } = renderHook(
      ({ tick }: { tick: number }) => {
        void tick
        return useChatUpdateExperience({ chatView: 'notes', onOpenSettingsTab })
      },
      { initialProps: { tick: 0 } },
    )
    await act(async () => { await Promise.resolve() })
    const first = result.current
    rerender({ tick: 1 })
    expect(result.current).toBe(first)

    const noop = () => {}
    const noopAsync = async () => {}
    const emptySet: ReadonlySet<string> = new Set()
    const emptyWaiting = new Map()
    const emptySkills: never[] = []
    notesCenterRenders = 0

    function Harness() {
      const [unrelatedTick, setUnrelatedTick] = useState(0)
      const settingsRef = useRef<SettingsShellHandle>(null)
      const updateExperience = useChatUpdateExperience({ chatView: 'notes', onOpenSettingsTab })
      const { markOnboardingFinished } = updateExperience
      const onOnboardingExit = useCallback(() => { markOnboardingFinished() }, [markOnboardingFinished])

      return (
        <>
          <button type="button" onClick={() => setUnrelatedTick((v) => v + 1)}>tick:{unrelatedTick}</button>
          <ChatCenterViewport
            chatView="notes"
            sidebarCollapsed={false}
            onExpandSidebar={noop}
            onNewConversation={noop}
            onOnboardingExit={onOnboardingExit}
            onSettingsChange={noop}
            settingsRef={settingsRef}
            settingsTab="chat"
            onSelectPluginSection={noop}
            onOpenEmbeddedSettings={noop}
            onSettingsClose={noop}
            onContentReady={noop}
            generatingConversationIds={emptySet}
            onSelectConversation={noop}
            onConversationDeleted={noop}
            onForceDropConversation={noop}
            onRefreshSidebar={noop}
            onSkillsChanged={noop}
            onMarketUse={noopAsync}
            dockWorkdir=""
            lang="zh"
            onOpenSettings={noop}
            onSelectLang={noop}
            onOpenUsage={noop}
            onOpenReleaseHighlights={updateExperience.openReleaseHighlightsFromAbout}
            resolveReleaseHighlightsLabel={updateExperience.resolveReleaseHighlightsLabel}
            onRender={noop}
            availableSkills={emptySkills}
            currentAssistantId={null}
            hasCurrentConversation={false}
            onStartAssistantChat={noop}
            onStartBuilderChat={noop}
            onApplyAssistant={noop}
            onOpenChatSettings={noop}
            onNewProjectChat={noop}
            workspaceRefreshKey={0}
            waitingConversations={emptyWaiting}
            registerTasksLeaveGuard={noop}
            onCreateTaskByChat={noop}
            automationToolbarHost={null}
          />
        </>
      )
    }

    render(<Harness />)
    await screen.findByTestId('mock-notes-center')
    const countBefore = notesCenterRenders
    act(() => { screen.getByRole('button', { name: 'tick:0' }).click() })
    expect(screen.getByRole('button', { name: 'tick:1' })).toBeInTheDocument()
    expect(notesCenterRenders).toBe(countBefore)
  })

  it('switches settings tab in-place on api.onOpenSettings without prompting to discard theme draft or unmounting SettingsShell', async () => {
    const { listeners } = stubChatApis()
    const confirmSpy = vi.spyOn(dialogQueue, 'confirmDialog').mockResolvedValue(false)
    window.history.replaceState(null, '', '#chat/settings?tab=themes')

    render(<Chat onSettingsChange={() => {}} />)
    await act(async () => { await vi.dynamicImportSettled() })
    const createThemeButton = await screen.findByRole('button', { name: /复制为自定义主题|Duplicate theme/i })
    act(() => { createThemeButton.click() })

    expect(listeners.onOpenSettings).toBeTypeOf('function')
    act(() => {
      listeners.onOpenSettings?.(undefined)
      window.dispatchEvent(new HashChangeEvent('hashchange'))
    })

    await waitFor(() => expect(window.location.hash).toBe('#chat/settings'))
    expect(confirmSpy).not.toHaveBeenCalled()
  })

  it('keeps #chat/schedules active when a previously viewed conversation is popped out', async () => {
    const { listeners } = stubChatApis()
    window.history.replaceState(null, '', '#chat/conv-1')

    render(<Chat onSettingsChange={() => {}} />)
    await act(async () => { await vi.dynamicImportSettled() })
    await screen.findByText('hello world')

    act(() => {
      window.location.hash = '#chat/schedules'
      window.dispatchEvent(new HashChangeEvent('hashchange'))
    })
    await screen.findByTestId('mock-tasks-center')

    act(() => {
      listeners.onConversationPopoutsChanged?.({ conversationIds: ['conv-1'] })
    })
    await act(async () => { await Promise.resolve() })

    expect(window.location.hash).toBe('#chat/schedules')
    expect(screen.getByTestId('mock-tasks-center')).toBeInTheDocument()
  })
})
