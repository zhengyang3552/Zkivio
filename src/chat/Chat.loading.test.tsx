import { Profiler, StrictMode } from 'react'
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeAll, expect, it, vi } from 'vitest'
import { api } from '../api/tauri'
import { ConnectionTransientError } from '../environment-runtime/public/index'
import type { ChatContextPayload, ChatStreamPayload } from '../api/tauri'
import { CHAT_PROTOCOL_VERSION, type ChatHistoryCursor } from '../generated/chatProtocol'
import * as chatModule from './api'
import { selectEnvironmentView } from '../api/environmentView'
import { chatApi } from './api'
import { recordChatConversationRevision } from '../api/chatProtocol'
import Chat from './Chat'
import { openChatImageViewer } from './imageViewer'
import { LAST_AGENT_RUNTIME_KEY } from './lastAgentRuntime'
import { draftKey, getComposerDraft, setComposerDraft, updateComposerDraft } from './composerDraft'
import { getSnapshot, reset } from './streamingStore'
import type { Conversation } from './types'

vi.mock('@xterm/xterm', () => ({ Terminal: class {} }))
vi.mock('@xterm/addon-webgl', () => ({ WebglAddon: class {} }))
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onFocusChanged: async () => () => {} }) }))
vi.mock('../api/settingsCache', async (original) => ({
  ...await original<typeof import('../api/settingsCache')>(),
  getSettingsCached: () => Promise.resolve({ chat: {}, providers: [] }),
}))

beforeAll(() => {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList
  Range.prototype.getBoundingClientRect = () => new DOMRect()
})

afterEach(() => { act(() => reset()); vi.restoreAllMocks() })

function checkpoint(after: ChatHistoryCursor | undefined, revision: number | null) {
  return { conversationRevision: revision,
    historyReplay: after && after.revision === revision ? { after, through: after, patches: [] } : undefined }
}

function mockConversationPair() {
  for (const key of Object.keys(api) as Array<keyof typeof api>) {
    if (key.startsWith('on') && typeof api[key] === 'function') vi.spyOn(api, key).mockResolvedValue(() => {})
  }
  vi.spyOn(api, 'scheduledTasksSnapshot').mockResolvedValue({ tasks: [], liveRuns: [] })
  const conversations: Conversation[] = ['switch-a', 'switch-b'].map(id => ({
    id, revision: 1, title: id, provider_id: '', model: '', created_at: 1, updated_at: 1, history_start: 0, history_source: '1', history_total: 1,
    messages: [{ id: `${id}-question`, role: 'user', content: `${id} question`, timestamp: 1 }],
  }))
  const read = async (id: string) => conversations.find(conversation => conversation.id === id)!
  vi.spyOn(chatApi, 'getConversations').mockResolvedValue(conversations.map(({ id }) => ({
    id, title: id, preview: '', provider_id: '', model: '', message_count: 1, created_at: 1, updated_at: 1,
  })))
  vi.spyOn(chatApi, 'getProjects').mockResolvedValue([])
  vi.spyOn(chatApi, 'getSets').mockResolvedValue([])
  vi.spyOn(chatApi, 'getAssistants').mockResolvedValue([])
  vi.spyOn(chatApi, 'getConversationPins').mockResolvedValue({})
  const windowReads = vi.spyOn(chatApi, 'getConversationWindow').mockImplementation(read)
  vi.spyOn(chatApi, 'syncConversation').mockImplementation(async (_id, after) => checkpoint(after, 1))
  vi.spyOn(chatApi, 'getConversation').mockImplementation(read)
  vi.spyOn(chatApi, 'getContextStats').mockResolvedValue({ contextState: {} })
  return { conversations, windowReads }
}

it.each(['sonnet', 'default'])('keeps the picked model for new chats after visiting a Claude chat using %s', async (claudeModel) => {
  const { conversations } = mockConversationPair()
  conversations[0].agent_runtime = { kind: 'external', externalAgentId: 'codex', externalModel: 'gpt-old' }
  conversations[1].agent_runtime = { kind: 'external', externalAgentId: 'claude', externalModel: claudeModel }
  vi.spyOn(chatApi, 'detectExternalAgentModels').mockImplementation(async id => {
    const model = id === 'codex' ? 'gpt-6.1' : 'sonnet'
    return { models: [{ id: model, label: model }], currentModel: model, reasoningOptions: [], reasoningByModel: {}, source: 'probed' }
  })
  vi.spyOn(chatApi, 'setAgentRuntime').mockImplementation(async (id, runtime) => {
    const target = conversations.find(c => c.id === id)!
    target.agent_runtime = runtime
    return { ...target, revision: ++target.revision }
  })
  window.history.replaceState(null, '', '#chat/switch-a')
  const view = render(<Chat onSettingsChange={() => {}} />)
  try {
    await act(async () => { await vi.dynamicImportSettled() })
    await screen.findByText('switch-a question')
    fireEvent.click(await screen.findByRole('button', { name: /codex.*gpt-old/i }))
    fireEvent.click(await screen.findByRole('button', { name: 'gpt-6.1' }))
    await screen.findByRole('button', { name: /codex.*gpt-6.1/i })
    fireEvent.click(screen.getByRole('button', { name: 'switch-b' }))
    await screen.findByText('switch-b question')
    await screen.findByRole('button', { name: /claude.*sonnet/i })
    fireEvent.keyDown(window, { key: 'n', metaKey: true })
    await waitFor(() => expect(window.location.hash).toBe('#chat'))
    expect(screen.getByRole('button', { name: /codex.*gpt-6.1/i })).toBeVisible()
  } finally {
    view.unmount()
    localStorage.removeItem(LAST_AGENT_RUNTIME_KEY)
  }
})

it('does not expose a default draft before a device project is resolved', async () => {
  mockConversationPair()
  let finish!: () => void
  const projects = new Promise<Awaited<ReturnType<typeof chatApi.getProjects>>>(resolve => {
    finish = () => resolve([{ id: 'win-folder', name: 'Windows workspace', created_at: 1, updated_at: 1 }])
  })
  vi.mocked(chatApi.getProjects).mockReturnValue(projects)
  window.history.replaceState(null, '', '#chat?project=win-folder')
  const view = render(<Chat onSettingsChange={() => {}} />)
  try {
    await act(async () => { await vi.dynamicImportSettled() })
    expect(screen.getByLabelText('正在加载会话模型')).toBeVisible()
    expect(screen.queryByRole('textbox')).toBeNull()
    await act(async () => finish())
    await waitFor(() => expect(window.location.hash).toBe('#chat'))
    expect(await screen.findByRole('textbox')).toBeVisible()
    expect(screen.queryByLabelText('正在加载会话模型')).toBeNull()
  } finally { view.unmount() }
})

it('keeps a project route pending across disconnection and lets only the new session complete it', async () => {
  mockConversationPair()
  vi.spyOn(chatModule, 'chatApiFor').mockReturnValue(chatApi)
  selectEnvironmentView('win', false, {})
  const hash = '#chat?project=win-folder'
  window.history.replaceState(null, '', hash)
  const reads = vi.mocked(chatApi.getProjects)
  let connected = false
  let reject!: () => void
  const lost = new Promise<never>((_, fail) => { reject = () => fail(new DOMException('closed', 'AbortError')) })
  reads.mockImplementation(() => connected
    ? Promise.resolve([{ id: 'win-folder', name: 'Windows workspace', created_at: 1, updated_at: 1 }]) : lost)
  const view = render(<Chat onSettingsChange={() => {}} />)
  try {
    await act(async () => { await vi.dynamicImportSettled() })
    await act(async () => { selectEnvironmentView('win'); reject() })
    expect(window.location.hash).toBe(hash)
    expect(screen.queryByRole('textbox')).toBeNull()
    connected = true
    await act(async () => { selectEnvironmentView('win', false, {}) })
    await waitFor(() => expect(window.location.hash).toBe('#chat'))
    expect(await screen.findByRole('textbox')).toBeVisible()
  } finally {
    view.unmount()
    selectEnvironmentView('', true)
  }
})

it.each([false, true])('starts a selected cold Windows conversation once before the background catalog requests (strict: %s)', async strict => {
  const { windowReads } = mockConversationPair()
  vi.spyOn(chatModule, 'chatApiFor').mockReturnValue(chatApi)
  selectEnvironmentView('win', false, {})
  window.history.replaceState(null, '', '#chat/switch-b')
  const chat = <Chat onSettingsChange={() => {}} />
  const view = render(strict ? <StrictMode>{chat}</StrictMode> : chat)
  try {
    await act(async () => { await vi.dynamicImportSettled() })
    expect(await screen.findByText('switch-b question')).toBeVisible()
    expect(windowReads).toHaveBeenCalledOnce()
    expect(windowReads).toHaveBeenCalledWith('switch-b', undefined, { markViewed: true })
    expect(windowReads.mock.invocationCallOrder[0]).toBeLessThan(vi.mocked(chatApi.getProjects).mock.invocationCallOrder[0])
  } finally {
    view.unmount()
    selectEnvironmentView('', true)
  }
})

it.each([false, true])('restores Mac → Windows → Mac across editor remounts before a slow replay completes (strict: %s)', async strict => {
  const { windowReads, conversations } = mockConversationPair()
  vi.spyOn(chatModule, 'chatApiFor').mockReturnValue(chatApi)
  conversations[0].agent_runtime = { kind: 'external', externalAgentId: 'codex', externalModel: 'gpt-mac' }
  const mac = {}
  const select = (id: string, host: string, connection: object) => {
    window.history.replaceState(null, '', '#chat/' + id)
    selectEnvironmentView(host, host === 'mac', connection)
  }
  select('switch-a', 'mac', mac)
  const chat = <Chat onSettingsChange={() => {}} />
  const view = render(strict ? <StrictMode>{chat}</StrictMode> : chat)
  try {
    await act(async () => { await vi.dynamicImportSettled() })
    await screen.findByText('switch-a question')
    act(() => select('switch-b', 'win', {}))
    await screen.findByText('switch-b question')
    windowReads.mockClear()
    let finish!: () => void
    vi.mocked(chatApi.syncConversation).mockImplementationOnce((_id, after) =>
      new Promise(resolve => { finish = () => resolve(checkpoint(after, 1)) }))
    act(() => select('switch-a', 'mac', mac))
    expect(await screen.findByText('switch-a question')).toBeVisible()
    expect(screen.queryByText('switch-b question')).toBeNull()
    expect(screen.getByRole('button', { name: /codex.*gpt-mac/i })).toBeDisabled()
    expect(windowReads).not.toHaveBeenCalled()
    await act(async () => finish())
    expect(screen.getByRole('button', { name: /codex.*gpt-mac/i })).toBeEnabled()
    expect(windowReads).not.toHaveBeenCalled()
  } finally {
    view.unmount()
    selectEnvironmentView('', true)
  }
})

it('keeps draft controls out of a cold conversation until the target runtime arrives', async () => {
  const { windowReads, conversations } = mockConversationPair()
  conversations[0].agent_runtime = { kind: 'external', externalAgentId: 'codex', externalModel: 'gpt-target' }
  let finish!: () => void
  windowReads.mockImplementationOnce(() => new Promise(resolve => { finish = () => resolve(conversations[0]) }))
  window.history.replaceState(null, '', '#chat/switch-a')
  const view = render(<Chat onSettingsChange={() => {}} />)
  try {
    await waitFor(() => expect(windowReads).toHaveBeenCalled())
    expect(screen.queryByRole('button', { name: /工具审批策略|Approval policy/i })).toBeNull()
    expect(screen.getByLabelText('正在加载会话模型')).toBeVisible()
    await act(async () => finish())
    expect(await screen.findByRole('button', { name: /codex.*gpt-target/i })).toBeEnabled()
    expect(screen.queryByLabelText('正在加载会话模型')).toBeNull()
  } finally { view.unmount() }
})

it('opens the retained draft and its controls immediately, then enables changes after replay', async () => {
  const { conversations, windowReads } = mockConversationPair()
  conversations[0].agent_runtime = { kind: 'external', externalAgentId: 'codex', externalModel: 'gpt-retained' }
  conversations[1].agent_runtime = { kind: 'external', externalAgentId: 'claude', externalModel: 'sonnet' }
  window.history.replaceState(null, '', '#chat/switch-a')
  const view = render(<Chat onSettingsChange={() => {}} />)
  await act(async () => { await vi.dynamicImportSettled() })
  await screen.findByText('switch-a question')
  fireEvent.click(await screen.findByRole('button', { name: 'switch-b' }))
  await screen.findByText('switch-b question')
  fireEvent.click(screen.getByRole('button', { name: /claude.*sonnet/i }))
  expect(screen.getByRole('dialog', { name: /claude.*sonnet/i })).toBeVisible()
  const send = vi.spyOn(chatApi, 'sendMessage')
  const replay = vi.mocked(chatApi.syncConversation)
  replay.mockClear()
  windowReads.mockClear()
  let finish!: () => void
  replay.mockImplementationOnce((_id, after) => new Promise(resolve => {
    finish = () => resolve({ conversationRevision: 2, historyReplay: {
      after: after!, through: { revision: 2, source: 'second' },
      patches: [{ revision: 2, updatedAt: 2, events: [{ type: 'title_updated', title: '新标题' }] }],
    } })
  }))
  fireEvent.click(await screen.findByRole('button', { name: 'switch-a' }))
  const retained = await screen.findByText('switch-a question')
  expect(window.location.hash).toBe('#chat/switch-a')
  expect(retained.closest('[inert]')).toBeNull()
  const model = screen.getByRole('button', { name: /codex.*gpt-retained/i })
  expect(model).toBeVisible()
  expect(model).toBeDisabled()
  expect(screen.getByRole('button', { name: /^(open in new window|在新窗口打开)$/i })).toBeDisabled()
  expect(screen.queryByRole('dialog', { name: /claude.*sonnet/i })).toBeNull()
  const editor = screen.getByRole('textbox')
  expect(editor).toHaveAttribute('contenteditable', 'true')
  fireEvent.paste(editor, { clipboardData: { files: [], getData: (type: string) => type === 'text/plain' ? 'Draft while catching up' : '' } })
  fireEvent.keyDown(editor, { key: 'Enter' })
  expect(send).not.toHaveBeenCalled()
  expect(editor.textContent).toBe('Draft while catching up')
  const summaries = conversations.map(({ id, title }) => ({
    id, title: id === 'switch-a' ? '新标题' : title, preview: '', provider_id: '', model: '',
    message_count: 1, created_at: 1, updated_at: 2,
  }))
  vi.mocked(chatApi.getConversations).mockResolvedValue(summaries)
  await act(async () => finish())
  expect(await screen.findByRole('button', { name: '新标题' })).toBeVisible()
  expect(model).toBeEnabled()
  expect(screen.getByRole('button', { name: /^(Send|发送)$/ })).toBeEnabled()
  expect(screen.getByText('switch-a question')).toBe(retained)
  expect(screen.getByRole('textbox').textContent).toBe('Draft while catching up')
  expect(replay).toHaveBeenCalledTimes(1)
  expect(windowReads).not.toHaveBeenCalled()
  view.unmount()
})

it.each([false, true])('keeps the retained conversation and draft until retry (empty: %s)', async empty => {
  const { windowReads, conversations } = mockConversationPair()
  if (empty) Object.assign(conversations[0], { messages: [], history_total: 0 })
  updateComposerDraft(draftKey('switch-a'), (draft) => ({ ...draft, input: '' }))
  const send = vi.spyOn(chatApi, 'sendMessage')
  window.history.replaceState(null, '', '#chat/switch-a')
  const view = render(<Chat onSettingsChange={() => {}} />)
  try {
    await act(async () => { await vi.dynamicImportSettled() })
    if (empty) await screen.findByRole('textbox')
    else await screen.findByText('switch-a question')
    fireEvent.click(await screen.findByRole('button', { name: 'switch-b' }))
    await screen.findByText('switch-b question')
    vi.mocked(chatApi.syncConversation).mockResolvedValueOnce(undefined)
    const failure = new ConnectionTransientError({ reason: 'transport', detail: 'offline' })
    windowReads.mockClear().mockRejectedValueOnce(failure).mockRejectedValueOnce(failure)
    fireEvent.click(screen.getByRole('button', { name: 'switch-a' }))
    const retry = await screen.findByRole('button', { name: /^(重试|Retry)$/ })
    expect(windowReads).toHaveBeenCalledTimes(2)
    expect(screen.queryByText('switch-b question')).toBeNull()
    expect(empty ? screen.getByRole('textbox') : screen.getByText('switch-a question')).toBeVisible()
    expect(window.location.hash).toBe('#chat/switch-a')
    const editor = screen.getByRole('textbox')
    fireEvent.paste(editor, { clipboardData: { files: [], getData: (type: string) => type === 'text/plain' ? 'offline draft' : '' } })
    fireEvent.keyDown(editor, { key: 'Enter' })
    expect(send).not.toHaveBeenCalled()
    fireEvent.click(retry)
    await waitFor(() => expect(screen.getByRole('button', { name: /^(Send|发送)$/ })).toBeEnabled())
    expect(screen.getByRole('textbox').textContent).toBe('offline draft')
    if (!empty) expect(screen.getByText('switch-a question')).toBeVisible()
    expect(windowReads).toHaveBeenCalledTimes(3)
    expect(send).not.toHaveBeenCalled()
  } finally {
    view.unmount()
    updateComposerDraft(draftKey('switch-a'), (draft) => ({ ...draft, input: '' }))
  }
})

it('recovers a cold route when connectivity returns without opening a blank new chat', async () => {
  const { windowReads } = mockConversationPair()
  const failure = new ConnectionTransientError({ reason: 'transport', detail: 'offline' })
  windowReads.mockRejectedValueOnce(failure).mockRejectedValueOnce(failure)
  window.history.replaceState(null, '', '#chat/switch-b')
  const view = render(<Chat onSettingsChange={() => {}} />)
  try {
    await act(async () => { await vi.dynamicImportSettled() })
    await screen.findByRole('button', { name: /^(重试|Retry)$/ })
    expect(screen.queryByRole('textbox')).toBeNull()
    expect(window.location.hash).toBe('#chat/switch-b')
    fireEvent(window, new Event('online'))
    await screen.findByText('switch-b question')
    expect(windowReads).toHaveBeenCalledTimes(3)
    expect(screen.queryByRole('button', { name: /^(重试|Retry)$/ })).toBeNull()
  } finally { view.unmount() }
})

it('releases an unverified preview after stale reads and restores its draft on a fresh selection', async () => {
  const { conversations, windowReads } = mockConversationPair()
  const id = 'warm-stale-target'
  conversations[0] = { ...conversations[0], id, title: id }
  vi.mocked(chatApi.getConversations).mockResolvedValue(conversations.map(({ id }) => ({
    id, title: id, preview: '', provider_id: '', model: '', message_count: 1, created_at: 1, updated_at: 1,
  })))
  window.history.replaceState(null, '', `#chat/${id}`)
  const view = render(<Chat onSettingsChange={() => {}} />)
  await act(async () => { await vi.dynamicImportSettled() })
  await screen.findByText('switch-a question')
  fireEvent.click(await screen.findByRole('button', { name: 'switch-b' }))
  await screen.findByText('switch-b question')
  let resume!: () => void
  vi.mocked(chatApi.syncConversation).mockImplementationOnce(() => new Promise(resolve => {
    resume = () => resolve({ conversationRevision: 2 })
  }))
  fireEvent.click(await screen.findByRole('button', { name: id }))
  await screen.findByText('switch-a question')
  fireEvent.paste(screen.getByRole('textbox'), { clipboardData: {
    files: [], getData: (type: string) => type === 'text/plain' ? 'Only for this conversation' : '',
  } })
  recordChatConversationRevision(id, 2)
  await act(async () => resume())
  expect(window.location.hash).toBe('#chat')
  expect(screen.queryByText('switch-a question')).toBeNull()
  expect(screen.getByRole('textbox')).not.toHaveTextContent('Only for this conversation')
  windowReads.mockResolvedValueOnce({ ...conversations[0], revision: 2 })
  fireEvent.click(await screen.findByRole('button', { name: id }))
  await screen.findByText('switch-a question')
  expect(screen.getByRole('textbox')).toHaveTextContent('Only for this conversation')
  expect(screen.getByRole('button', { name: /^(Send|发送)$/ })).toBeEnabled()
  view.unmount()
})

it('applies a missed edit from a fresh window and rejects a late deletion after switching away', async () => {
  const { conversations, windowReads } = mockConversationPair()
  window.history.replaceState(null, '', '#chat/switch-a')
  const view = render(<Chat onSettingsChange={() => {}} />)
  await act(async () => { await vi.dynamicImportSettled() })
  await screen.findByText('switch-a question')
  fireEvent.click(await screen.findByRole('button', { name: 'switch-b' }))
  await screen.findByText('switch-b question')

  let finish!: (revision: number | null) => void
  const delayReplay = () => vi.mocked(chatApi.syncConversation).mockImplementationOnce(
    (_id, after) => new Promise(resolve => { finish = revision => resolve(checkpoint(after, revision)) }))
  delayReplay()
  fireEvent.click(await screen.findByRole('button', { name: 'switch-a' }))
  await screen.findByText('switch-a question')
  const updated = { ...conversations[0], revision: 2, messages: [
    { id: 'edited', role: 'user' as const, content: 'edited in another window', timestamp: 2 },
  ] }
  windowReads.mockResolvedValueOnce(updated)
  await act(async () => finish(2))
  await screen.findByText('edited in another window')
  expect(screen.queryByText('switch-a question')).not.toBeInTheDocument()

  delayReplay()
  fireEvent.click(await screen.findByRole('button', { name: 'switch-b' }))
  await screen.findByText('switch-b question')
  vi.mocked(chatApi.syncConversation).mockImplementationOnce(async (_id, after) => checkpoint(after, 2))
  fireEvent.click(await screen.findByRole('button', { name: 'switch-a' }))
  await screen.findByText('edited in another window')
  await act(async () => finish(null))
  expect(window.location.hash).toBe('#chat/switch-a')

  windowReads.mockRejectedValueOnce(new Error('Conversation no longer exists'))
  fireEvent.click(await screen.findByRole('button', { name: 'switch-b' }))
  await waitFor(() => expect(window.location.hash).toBe('#chat'))
  expect(screen.queryByText('switch-b question')).not.toBeInTheDocument()
  view.unmount()
})

it('keeps previews, queued sends and pending approvals scoped to their running conversation', async () => {
  const { conversations, windowReads } = mockConversationPair()
  let streamEvent!: (payload: ChatStreamPayload) => void
  let toolApproval!: Parameters<typeof api.onChatToolConfirm>[0]
  let openEvent!: Parameters<typeof api.onChatOpenConversation>[0]
  vi.spyOn(api, 'onChatStream').mockImplementation(async handler => { streamEvent = handler; return () => {} })
  vi.spyOn(api, 'onChatToolConfirm').mockImplementation(async handler => { toolApproval = handler; return () => {} })
  vi.spyOn(api, 'onChatOpenConversation').mockImplementation(async handler => { openEvent = handler; return () => {} })
  const mixedCommits: string[] = []
  const observeCommit = () => {
    const liveMessageId = getSnapshot().messageId
    for (const conversation of conversations) {
      if (liveMessageId && liveMessageId !== `${conversation.id}-answer`
        && document.querySelector(`[data-message-id="${conversation.id}-question"]`)) {
        mixedCommits.push(`${conversation.id}: ${liveMessageId}`)
      }
    }
  }
  window.history.replaceState(null, '', '#chat/switch-a')
  const view = render(<Profiler id="switch" onRender={observeCommit}><Chat onSettingsChange={() => {}} /></Profiler>)
  // The first message pane is lazy-loaded. Wait for that import before inspecting its committed history.
  await act(async () => { await vi.dynamicImportSettled() })
  await screen.findByText('switch-a question')
  await act(async () => {
    for (const conversation of conversations) {
      const envelope = {
        protocolVersion: CHAT_PROTOCOL_VERSION, scope: 'run' as const, conversationId: conversation.id,
        runId: `${conversation.id}-run`, messageId: `${conversation.id}-answer`, seq: 1, baseRevision: 1,
      }
      streamEvent({ ...envelope, type: 'run_started', recovery: null })
      streamEvent({ ...envelope, seq: 2, type: 'text_delta', delta: `${conversation.id} answer`, segment: null })
    }
  })
  await waitFor(() => expect(getSnapshot().messageId).toBe('switch-a-answer'))
  for (const id of ['switch-b', 'switch-a']) {
    await act(async () => openEvent({ conversationId: id }))
    await screen.findByText(`${id} question`)
    await waitFor(() => expect(getSnapshot().messageId).toBe(`${id}-answer`))
  }
  expect(mixedCommits).toEqual([])
  // Both conversations are still running. Leaving one from the sidebar keeps
  // its loaded window, so coming back while it is unchanged reads nothing.
  windowReads.mockClear()
  for (const id of ['switch-b', 'switch-a', 'switch-b']) {
    let finish!: (value: number) => void
    vi.mocked(chatApi.syncConversation).mockImplementationOnce((_id, after) => new Promise(resolve => { finish = revision => resolve(checkpoint(after, revision)) }))
    fireEvent.click(await screen.findByRole('button', { name: id }))
    await screen.findByText(`${id} question`)
    await waitFor(() => expect(getSnapshot().messageId).toBe(`${id}-answer`))
    expect(window.location.hash).toBe(`#chat/${id}`)
    await act(async () => finish(1))
  }
  expect(mixedCommits).toEqual([])
  expect(windowReads).not.toHaveBeenCalled()
  expect(chatApi.getConversation).not.toHaveBeenCalled()

  const input = screen.getByRole('textbox')
  act(() => updateComposerDraft(draftKey('switch-b'), (draft) => ({ ...draft, input: 'Queued for B' })))
  fireEvent.keyDown(input, { key: 'Enter' })
  expect((await screen.findByText('Queued for B')).closest('[data-chat-message-list-item="injected-user"]')).toBeInTheDocument()
  fireEvent.click(await screen.findByRole('button', { name: 'switch-a' }))
  await screen.findByText('switch-a question')

  const finished = { ...conversations[1], revision: 2, messages: [
    ...conversations[1].messages,
    { id: 'switch-b-answer', role: 'assistant' as const, content: 'Finished B', timestamp: 2 },
  ] }
  vi.mocked(chatApi.getConversation).mockResolvedValueOnce(finished)
  const send = vi.spyOn(chatApi, 'sendMessage').mockResolvedValue(finished)
  await act(async () => streamEvent({
    protocolVersion: CHAT_PROTOCOL_VERSION, scope: 'run', conversationId: 'switch-b',
    runId: 'switch-b-run', messageId: 'switch-b-answer', seq: 3, baseRevision: 1,
    type: 'run_completed', full: 'Finished B', conversationRevision: 2,
  }))
  expect(send.mock.calls[0]?.slice(0, 2)).toEqual(['switch-b', 'Queued for B'])
  expect(screen.getByText('switch-a question')).toBeVisible()
  expect(getSnapshot().messageId).toBe('switch-a-answer')

  let failStop!: (error: Error) => void
  const cancel = vi.spyOn(chatApi, 'cancelStream').mockImplementation(() => new Promise((_, reject) => { failStop = reject }))
  await act(async () => toolApproval({
    conversationId: 'switch-a', runId: 'switch-a-run', interactionId: 'approval-a', toolCallId: 'tool-a',
    name: 'fixture-tool', source: 'native', argumentsPreview: 'An approval for A',
  }))
  expect(await screen.findByText('An approval for A')).toBeVisible()
  fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Escape' })
  await waitFor(() => expect(cancel).toHaveBeenCalledWith('switch-a'))
  expect(screen.queryByText('An approval for A')).not.toBeInTheDocument()
  await act(async () => failStop(new Error('Stop request failed')))
  expect(await screen.findByText('An approval for A')).toBeVisible()
  expect(getSnapshot().streaming).toBe(true)
  view.unmount()
})

it('keeps sidebar reads idle while the open conversation receives context updates', async () => {
  // Native event transport is the seam; Chat, routing, context and Sidebar are real.
  for (const key of Object.keys(api) as Array<keyof typeof api>) {
    if (key.startsWith('on') && typeof api[key] === 'function') {
      vi.spyOn(api, key).mockResolvedValue(() => {})
    }
  }
  vi.spyOn(api, 'scheduledTasksSnapshot').mockResolvedValue({ tasks: [], liveRuns: [] })
  let contextEvent!: (payload: ChatContextPayload) => void
  vi.spyOn(api, 'onChatContext').mockImplementation(async handler => {
    contextEvent = handler
    return () => {}
  })
  const reads = vi.spyOn(chatApi, 'getConversations').mockResolvedValue([])
  vi.spyOn(chatApi, 'getProjects').mockResolvedValue([])
  vi.spyOn(chatApi, 'getSets').mockResolvedValue([])
  vi.spyOn(chatApi, 'getAssistants').mockResolvedValue([])
  vi.spyOn(chatApi, 'getConversationPins').mockResolvedValue({})
  const conversation = {
    id: 'conv_loading_test', revision: 1, title: 'Loading regression', provider_id: '', model: '',
    messages: [], created_at: 1, updated_at: 1,
  }
  vi.spyOn(chatApi, 'getConversationWindow').mockResolvedValue(conversation)
  vi.spyOn(chatApi, 'getContextStats').mockResolvedValue({ contextState: {} })
  window.history.replaceState(null, '', '#chat/conv_loading_test')
  const view = render(<Chat onSettingsChange={() => {}} />)
  await screen.findByText('Loading regression')
  await act(async () => {})
  const loaded = reads.mock.calls.length
  for (let usedTokens = 1; usedTokens <= 10; usedTokens++) {
    await act(async () => contextEvent({ conversationId: conversation.id, live: { usedTokens, contextWindowTokens: 1000 } }))
  }
  expect(reads.mock.calls.length).toBe(loaded)
  expect(window.location.hash).toBe('#chat/conv_loading_test')
  view.unmount()
})

it('closes the image preview when switching conversations or starting a new chat and portals its bar into the titlebar', async () => {
  const { conversations } = mockConversationPair()
  conversations[0] = { ...conversations[0], id: 'viewer-a', title: 'viewer-a', messages: [{ id: 'viewer-a-q', role: 'user', content: 'viewer-a question', timestamp: 1 }] }
  conversations[1] = { ...conversations[1], id: 'viewer-b', title: 'viewer-b', messages: [{ id: 'viewer-b-q', role: 'user', content: 'viewer-b question', timestamp: 1 }] }
  vi.mocked(chatApi.getConversations).mockResolvedValue(conversations.map(({ id, title }) => ({
    id, title, preview: '', provider_id: '', model: '', message_count: 1, created_at: 1, updated_at: 1,
  })))
  window.history.replaceState(null, '', '#chat/viewer-a')
  const view = render(<Chat onSettingsChange={() => {}} />)
  try {
    await act(async () => { await vi.dynamicImportSettled() })
    await screen.findByText('viewer-a question')

    act(() => {
      openChatImageViewer({
        src: 'data:image/png;base64,VEhVTUI=',
        name: 'preview-a.png',
        conversationId: 'viewer-a',
      })
    })
    const viewer = await screen.findByRole('region', { name: '图片查看' })
    expect(viewer.querySelector('header')).toBeNull()
    const titlebar = view.container.querySelector('.chat-titlebar-strip')
    expect(titlebar).not.toBeNull()
    expect(titlebar?.textContent).toContain('preview-a.png')

    // 切换到另一条对话后预览立即关闭，不再停留在旧图
    fireEvent.click(await screen.findByRole('button', { name: 'viewer-b' }))
    await screen.findByText('viewer-b question')
    expect(screen.queryByRole('region', { name: '图片查看' })).toBeNull()

    // 切回原对话后旧预览不会重新弹出
    fireEvent.click(await screen.findByRole('button', { name: 'viewer-a' }))
    await screen.findByText('viewer-a question')
    expect(screen.queryByRole('region', { name: '图片查看' })).toBeNull()

    // 新建对话同样关闭图片预览
    act(() => {
      openChatImageViewer({
        src: 'data:image/png;base64,VEhVTUI=',
        name: 'preview-new.png',
        conversationId: 'viewer-a',
      })
    })
    await screen.findByRole('region', { name: '图片查看' })
    fireEvent.keyDown(window, { key: 'n', metaKey: true })
    await waitFor(() => expect(window.location.hash).toBe('#chat'))
    expect(screen.queryByRole('region', { name: '图片查看' })).toBeNull()
  } finally {
    view.unmount()
  }
})

it('restores queued texts to the target conversation draft and gates status notes by inFlight and popout ownership', async () => {
  mockConversationPair()
  let queuedRestored!: (payload: { conversationId: string; texts: string[] }) => void
  let statusNote!: (payload: { conversationId: string; runId: string; note: string | null }) => void
  let popoutsChanged!: (payload: { conversationIds: string[] }) => void
  let streamEvent!: (payload: ChatStreamPayload) => void
  vi.spyOn(api, 'onChatQueuedTextsRestored').mockImplementation(async (handler) => {
    queuedRestored = handler
    return () => {}
  })
  vi.spyOn(api, 'onChatStatusNote').mockImplementation(async (handler) => {
    statusNote = handler
    return () => {}
  })
  vi.spyOn(api, 'onConversationPopoutsChanged').mockImplementation(async (handler) => {
    popoutsChanged = handler
    return () => {}
  })
  vi.spyOn(api, 'onChatStream').mockImplementation(async (handler) => {
    streamEvent = handler
    return () => {}
  })
  vi.spyOn(chatApi, 'listConversationPopouts').mockResolvedValue([])

  window.history.replaceState(null, '', '#chat/switch-a')
  setComposerDraft(draftKey('switch-a'), { input: '', quotes: [], attachments: [] })
  setComposerDraft(draftKey('switch-b'), { input: '', quotes: [], attachments: [] })

  const view = render(<Chat onSettingsChange={() => {}} />)
  try {
    await act(async () => { await vi.dynamicImportSettled() })
    await screen.findByText('switch-a question')

    // 1. Background conversation queued texts restore into switch-b's draft without polluting switch-a's live composer.
    await act(async () => {
      queuedRestored({ conversationId: 'switch-b', texts: ['follow up 1', 'follow up 2'] })
    })
    expect(getComposerDraft(draftKey('switch-b'))?.input).toBe('follow up 1\n\nfollow up 2')
    expect(getComposerDraft(draftKey('switch-a'))?.input ?? '').toBe('')

    // 2. Popped-out conversation ignores queued-text restoration.
    await act(async () => {
      popoutsChanged({ conversationIds: ['switch-b'] })
    })
    await act(async () => {
      queuedRestored({ conversationId: 'switch-b', texts: ['ignored while popped out'] })
    })
    expect(getComposerDraft(draftKey('switch-b'))?.input).toBe('follow up 1\n\nfollow up 2')

    // 3. Status note is ignored when conversation is idle (not inFlight).
    await act(async () => {
      statusNote({ conversationId: 'switch-a', runId: 'run-a', note: 'Should be ignored while idle' })
    })
    expect(getSnapshot().statusNote).toBeNull()

    // 4. Once switch-a is inFlight, status note is accepted.
    await act(async () => {
      streamEvent({
        protocolVersion: CHAT_PROTOCOL_VERSION,
        scope: 'run',
        conversationId: 'switch-a',
        runId: 'run-a',
        messageId: 'switch-a-reply',
        seq: 1,
        baseRevision: 1,
        type: 'run_started',
        recovery: null,
      })
    })
    await act(async () => {
      statusNote({ conversationId: 'switch-a', runId: 'run-a', note: 'Retrying upstream...' })
    })
    await waitFor(() => {
      expect(getSnapshot().statusNote).toBe('Retrying upstream...')
    })
  } finally {
    setComposerDraft(draftKey('switch-a'), { input: '', quotes: [], attachments: [] })
    setComposerDraft(draftKey('switch-b'), { input: '', quotes: [], attachments: [] })
    view.unmount()
  }
})

it('keeps the model bar and bottom composer visible while scoping the loading overlay to the message area', async () => {
  const { conversations, windowReads } = mockConversationPair()
  conversations[0] = {
    ...conversations[0],
    id: 'load-a',
    title: 'load-a',
    agent_runtime: { kind: 'external', externalAgentId: 'codex', externalModel: 'gpt-first' },
    messages: [{ id: 'load-a-q', role: 'user', content: 'load-a question', timestamp: 1 }],
  }
  conversations[1] = {
    ...conversations[1],
    id: 'load-b',
    title: 'load-b',
    agent_runtime: { kind: 'external', externalAgentId: 'claude', externalModel: 'sonnet' },
    messages: [{ id: 'load-b-q', role: 'user', content: 'load-b question', timestamp: 1 }],
  }
  vi.mocked(chatApi.getConversations).mockResolvedValue(conversations.map((conversation) => ({
    id: conversation.id,
    title: conversation.title,
    preview: '',
    provider_id: conversation.provider_id,
    model: conversation.model,
    agent_runtime: conversation.agent_runtime,
    message_count: 1,
    created_at: 1,
    updated_at: 1,
  })))
  window.history.replaceState(null, '', '#chat/load-a')
  const view = render(<Chat onSettingsChange={() => {}} />)
  try {
    await act(async () => { await vi.dynamicImportSettled() })
    await screen.findByText('load-a question')
    let finishSecond: (() => void) | undefined
    windowReads.mockImplementationOnce(() => new Promise(resolve => { finishSecond = () => resolve(conversations[1]) }))
    fireEvent.click(await screen.findByRole('button', { name: 'load-b' }))
    await waitFor(() => expect(finishSecond).toBeTypeOf('function'))

    // Model selector shows the target conversation's runtime instead of collapsing into a blank placeholder,
    // and the bottom composer stays mounted and interactive for drafting (never inside [inert]).
    const model = await screen.findByRole('button', { name: /claude.*sonnet/i })
    expect(model).toBeVisible()
    expect(model).toBeDisabled()
    expect(screen.queryByLabelText('正在加载会话模型')).toBeNull()
    const editor = screen.getByRole('textbox')
    expect(editor).toBeVisible()
    expect(editor.closest('[inert]')).toBeNull()
    expect(editor.closest('.chat-conversation-loading')).toBeNull()
    expect(screen.getByRole('button', { name: /^(Send|发送)$/ })).toBeDisabled()

    await act(async () => finishSecond?.())
    await screen.findByText('load-b question')
    expect(screen.getByRole('button', { name: /claude.*sonnet/i })).toBeEnabled()
    expect(screen.getByRole('textbox')).toBeVisible()
  } finally {
    view.unmount()
  }
})
