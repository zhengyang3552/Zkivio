// @vitest-environment jsdom
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { api } from '../../api/tauri'
import { chatApi, type SideAskStreamEvent, type SideAskStreamRequest } from '../api'
import { loadLastSideAskModel, loadLastThinkingLevel, saveLastThinkingLevel } from '../composer/composerPreferences'
import { onComposerInsert } from '../composerInsert'
import { SideAskPanel } from './SideAskPanel'
import {
  clearSideAskSession,
  disposeSideAskStreamListener,
  ensureSideAskStreamListener,
  getOrCreateSideAskSession,
  migrateSideAskSession,
  resetSideAskSessionsForTest,
  sideAskSessionKeyFor,
} from './sideAskStore'

vi.mock('../ModelSelector', () => ({
  ModelSelector: ({ currentModel, onModelChange }: {
    currentProviderId: string
    currentModel: string
    onModelChange: (providerId: string, model: string) => void
  }) => (
    <button type="button" onClick={() => onModelChange('p-alt', 'alt-model')}>
      {currentModel || 'default-model'}
    </button>
  ),
}))

vi.mock('../ChatMarkdown', () => ({
  ChatMarkdown: ({ content }: { content: string }) => <div data-testid="side-ask-md">{content}</div>,
}))

let streamListener: ((event: SideAskStreamEvent) => void) | null = null

beforeEach(() => {
  localStorage.clear()
  resetSideAskSessionsForTest()
  streamListener = null
  vi.spyOn(chatApi, 'onSideAskStream').mockImplementation(async (cb) => {
    streamListener = cb
    return () => {
      if (streamListener === cb) streamListener = null
    }
  })
  vi.spyOn(chatApi, 'cancelSideAsk').mockResolvedValue(true)
  vi.spyOn(api, 'thinkingCapabilitiesForModel').mockImplementation(async (model) => model === 'plain-model'
    ? { levels: [], offMode: 'not_applicable' }
    : { levels: ['low', 'medium', 'high'], offMode: 'supported' })
})

afterEach(() => {
  vi.restoreAllMocks()
  resetSideAskSessionsForTest()
})

describe('SideAskPanel', () => {
  const panel = (model: string, level: 'low' | 'medium' | 'high' | null, conversationId = 'side-model-test') => (
    <SideAskPanel
      active
      lang="en"
      conversationId={conversationId}
      defaultProviderId="main-provider"
      defaultModel={model}
      defaultThinkingLevel={level}
      request={null}
    />
  )

  const effort = () => screen.findByRole('button', { name: 'Reasoning effort' })

  async function ask(question: string) {
    const input = screen.getByLabelText('Side ask input')
    fireEvent.change(input, { target: { value: question } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await screen.findByText(`Reply to ${question}`)
  }

  const reply = async ({ requestId, providerId, model, messages }: SideAskStreamRequest) => ({
    requestId, reason: 'done', reasoning: '', providerId: providerId ?? '', model: model ?? '',
    content: `Reply to ${messages.at(-1)?.content}`,
  })

  it('uses the current main model and effective effort for every inherited request', async () => {
    const stream = vi.spyOn(chatApi, 'sideAskStream').mockImplementation(reply)
    const view = render(panel('first-model', null))
    expect(await effort()).toHaveTextContent('High')
    expect(screen.getByRole('button', { name: 'first-model' })).toBeVisible()
    await ask('First question')
    expect(stream.mock.lastCall?.[0]).toMatchObject({ providerId: 'main-provider', model: 'first-model', thinkingLevel: 'high' })

    view.rerender(panel('second-model', 'medium'))
    expect(await effort()).toHaveTextContent('Medium')
    expect(screen.getByRole('button', { name: 'second-model' })).toBeVisible()
    await ask('Second question')
    expect(stream.mock.lastCall?.[0]).toMatchObject({ providerId: 'main-provider', model: 'second-model', thinkingLevel: 'medium' })

    await act(async () => { view.rerender(panel('plain-model', 'high')) })
    await ask('Plain model question')
    expect(screen.queryByRole('button', { name: 'Reasoning effort' })).not.toBeInTheDocument()
    expect(stream.mock.lastCall?.[0]).toMatchObject({ model: 'plain-model', thinkingLevel: null })
    expect(loadLastSideAskModel()).toBeNull()
  })

  it('remembers the effective pair after changing either control and reopening', async () => {
    saveLastThinkingLevel('high')
    const stream = vi.spyOn(chatApi, 'sideAskStream').mockImplementation(reply)
    const view = render(panel('first-model', 'high'))
    fireEvent.click(await effort())
    fireEvent.click(await screen.findByRole('option', { name: 'Low' }))
    expect(loadLastSideAskModel()).toEqual({ providerId: 'main-provider', model: 'first-model', thinkingLevel: 'low' })
    expect(loadLastThinkingLevel()).toBe('high')

    view.unmount()
    const reopened = render(panel('second-model', 'medium', 'other-conversation'))
    expect(await effort()).toHaveTextContent('Low')
    await ask('Remembered effort')
    expect(stream.mock.lastCall?.[0]).toMatchObject({ providerId: 'main-provider', model: 'first-model', thinkingLevel: 'low' })

    fireEvent.click(screen.getByRole('button', { name: 'first-model' }))
    reopened.unmount()
    render(panel('third-model', 'medium', 'third-conversation'))
    expect(await effort()).toHaveTextContent('Low')
    expect(screen.getByRole('button', { name: 'alt-model' })).toBeVisible()
    await ask('Remembered model')
    expect(stream.mock.lastCall?.[0]).toMatchObject({ providerId: 'p-alt', model: 'alt-model', thinkingLevel: 'low' })
  })

  it('streams reasoning + text deltas for a quoted selection and supports quoting the reply back to main chat', async () => {
    let resolveStream!: (value: Awaited<ReturnType<typeof chatApi.sideAskStream>>) => void
    const streamSpy = vi.spyOn(chatApi, 'sideAskStream').mockImplementation(
      () => new Promise((resolve) => { resolveStream = resolve }),
    )

    const insertedQuotes: string[] = []
    const unsubQuote = onComposerInsert((text) => insertedQuotes.push(text))

    try {
      render(
        <SideAskPanel
          active
          lang="zh"
          conversationId="conv-1"
          defaultProviderId="p1"
          defaultModel="gpt-5"
          request={{ quote: '保留空文件夹结构', sourceMessageId: 'msg-42', nonce: 1 }}
        />,
      )

      expect(screen.getByRole('heading', { name: '保留空文件夹结构' })).toBeInTheDocument()
      expect(screen.getAllByText('保留空文件夹结构').length).toBeGreaterThanOrEqual(2)
      fireEvent.click(screen.getByRole('button', { name: '解释这段' }))

      await waitFor(() => expect(streamSpy).toHaveBeenCalledTimes(1))
      const callArg = streamSpy.mock.calls[0][0]
      expect(callArg.conversationId).toBe('conv-1')
      expect(callArg.includeConversationContext).toBe(true)
      expect(callArg.sourceMessageId).toBe('msg-42')
      expect(callArg.messages[0]).toMatchObject({
        role: 'user',
        quotedText: '保留空文件夹结构',
      })

      act(() => {
        streamListener?.({ requestId: callArg.requestId, kind: 'reasoning', delta: '分析中…' })
        streamListener?.({ requestId: callArg.requestId, kind: 'delta', delta: '意思是目录骨架保留，' })
        streamListener?.({ requestId: callArg.requestId, kind: 'delta', delta: '只清掉了可重新生成的产物。' })
        streamListener?.({
          requestId: callArg.requestId,
          kind: 'done',
          reason: 'done',
          full: '意思是目录骨架保留，只清掉了可重新生成的产物。',
          reasoning: '分析中…',
        })
        resolveStream({
          requestId: callArg.requestId,
          reason: 'done',
          content: '意思是目录骨架保留，只清掉了可重新生成的产物。',
          reasoning: '分析中…',
          providerId: 'p1',
          model: 'gpt-5',
        })
      })

      expect(await screen.findByText('意思是目录骨架保留，只清掉了可重新生成的产物。')).toBeInTheDocument()
      fireEvent.click(screen.getByRole('button', { name: '引用回主对话' }))
      expect(insertedQuotes).toEqual(['意思是目录骨架保留，只清掉了可重新生成的产物。'])
      expect(screen.getByRole('button', { name: '已引用' })).toBeInTheDocument()

      // 顶栏「带回主对话」将本次旁路问答结论带回主输入框
      fireEvent.click(screen.getByRole('button', { name: '带回主对话' }))
      expect(insertedQuotes[1]).toContain('意思是目录骨架保留，只清掉了可重新生成的产物。')
    } finally {
      unsubQuote()
    }
  })

  it('cancels an active stream when clicking stop and isolates sessions per conversation', async () => {
    let activeReqId = ''
    vi.spyOn(chatApi, 'sideAskStream').mockImplementation((req) => {
      activeReqId = req.requestId
      return new Promise(() => {})
    })

    const view = render(
      <SideAskPanel
        active
        lang="zh"
        conversationId="conv-a"
        defaultProviderId="p1"
        defaultModel="gpt-5"
        request={null}
      />,
    )

    // 关闭主对话上下文开关
    const contextToggle = screen.getByRole('button', { name: '主对话' })
    expect(contextToggle).toHaveAttribute('aria-pressed', 'true')
    fireEvent.click(contextToggle)
    expect(contextToggle).toHaveAttribute('aria-pressed', 'false')

    const input = screen.getByLabelText('旁路提问输入框')
    fireEvent.change(input, { target: { value: '帮我确认一下' } })
    fireEvent.keyDown(input, { key: 'Enter' })

    await waitFor(() => expect(activeReqId).not.toBe(''))
    expect(chatApi.sideAskStream).toHaveBeenCalledWith(
      expect.objectContaining({ includeConversationContext: false }),
    )

    fireEvent.click(screen.getByRole('button', { name: '停止生成' }))
    expect(chatApi.cancelSideAsk).toHaveBeenCalledWith(activeReqId)

    // 切换到另一条主对话：完全隔离，不串话
    view.rerender(
      <SideAskPanel
        active
        lang="zh"
        conversationId="conv-b"
        defaultProviderId="p1"
        defaultModel="gpt-5"
        request={null}
      />,
    )
    expect(screen.queryByText('帮我确认一下')).not.toBeInTheDocument()

    // 切回原对话：记录依然保留
    view.rerender(
      <SideAskPanel
        active
        lang="zh"
        conversationId="conv-a"
        defaultProviderId="p1"
        defaultModel="gpt-5"
        request={null}
      />,
    )
    expect(screen.getByRole('heading', { name: '帮我确认一下' })).toBeInTheDocument()
    expect(screen.getAllByText('帮我确认一下').length).toBeGreaterThanOrEqual(2)
  })

  it('clears sourceMessageId when removing pending quote, shows Retry on pre-token cancel, and formats English bring-back with ASCII colons', async () => {
    let resolveListen!: () => void
    let listenResolved = false
    vi.spyOn(chatApi, 'onSideAskStream').mockImplementation(async (cb) => {
      streamListener = cb
      await new Promise<void>((resolve) => {
        resolveListen = () => {
          listenResolved = true
          resolve()
        }
      })
      return () => {
        if (streamListener === cb) streamListener = null
      }
    })

    const streamCalls: Array<{ requestId: string; sourceMessageId?: string | null }> = []
    let resolveStream!: (value: Awaited<ReturnType<typeof chatApi.sideAskStream>>) => void
    vi.spyOn(chatApi, 'sideAskStream').mockImplementation((req) => {
      expect(listenResolved).toBe(true)
      streamCalls.push({ requestId: req.requestId, sourceMessageId: req.sourceMessageId })
      return new Promise((resolve) => { resolveStream = resolve })
    })

    const onRequestHandled = vi.fn()
    const inserted: string[] = []
    const unsub = onComposerInsert((text) => inserted.push(text))

    try {
      render(
        <SideAskPanel
          active
          lang="en"
          conversationId="conv-en"
          defaultProviderId="p1"
          defaultModel="gpt-5"
          request={{ quote: 'stale quote', sourceMessageId: 'msg-99', nonce: 7 }}
          onRequestHandled={onRequestHandled}
        />,
      )

      expect(onRequestHandled).toHaveBeenCalledWith(7)

      // Removing the quote must also clear sourceMessageId
      fireEvent.click(screen.getByRole('button', { name: 'Remove quote' }))
      const input = screen.getByLabelText('Side ask input')
      fireEvent.change(input, { target: { value: 'Fresh question' } })
      fireEvent.keyDown(input, { key: 'Enter' })

      // Stream must wait until onSideAskStream subscription resolves
      await act(async () => { await Promise.resolve() })
      expect(streamCalls).toHaveLength(0)

      await act(async () => { resolveListen() })
      await waitFor(() => expect(streamCalls).toHaveLength(1))
      expect(streamCalls[0].sourceMessageId).toBeNull()

      // Cancel before any token arrives -> Retry button must still be rendered
      act(() => {
        streamListener?.({
          requestId: streamCalls[0].requestId,
          kind: 'done',
          reason: 'cancelled',
          full: '',
        })
        resolveStream({
          requestId: streamCalls[0].requestId,
          reason: 'cancelled',
          content: '',
          reasoning: '',
          providerId: 'p1',
          model: 'gpt-5',
        })
      })

      const retryBtn = await screen.findByRole('button', { name: 'Retry' })
      fireEvent.click(retryBtn)
      await waitFor(() => expect(streamCalls).toHaveLength(2))

      act(() => {
        streamListener?.({
          requestId: streamCalls[1].requestId,
          kind: 'done',
          reason: 'done',
          full: 'Clear answer',
        })
        resolveStream({
          requestId: streamCalls[1].requestId,
          reason: 'done',
          content: 'Clear answer',
          reasoning: '',
          providerId: 'p1',
          model: 'gpt-5',
        })
      })

      expect(await screen.findByText('Clear answer')).toBeInTheDocument()
      fireEvent.click(screen.getByRole('button', { name: 'Add to chat' }))
      expect(inserted[0]).toBe('Side question: Fresh question\n\nConclusion:\nClear answer')
    } finally {
      unsub()
    }
  })

  it('scopes sourceMessageId per user turn, handles empty/truncated replies, and prevents fake bring-back success', async () => {
    const calls: Array<{ sourceMessageId?: string | null; includeConversationContext?: boolean }> = []
    const replyQueue: Array<Awaited<ReturnType<typeof chatApi.sideAskStream>>> = []
    vi.spyOn(chatApi, 'sideAskStream').mockImplementation(async (req) => {
      calls.push({
        sourceMessageId: req.sourceMessageId,
        includeConversationContext: req.includeConversationContext,
      })
      const next = replyQueue.shift()!
      return { ...next, requestId: req.requestId }
    })

    const view = render(
      <SideAskPanel
        active
        lang="zh"
        conversationId="conv-turns"
        hasConversationContext={false}
        defaultProviderId="p1"
        defaultModel="gpt-5"
        request={{ quote: '第一段引用', sourceMessageId: 'msg-1', nonce: 1 }}
      />,
    )

    // 空白对话不显示主对话上下文开关
    expect(screen.queryByRole('button', { name: '主对话' })).toBeNull()

    // 第一轮仅用引用（不打字）直接发送，且模型返回空正文 -> 必须显示空回复提示并提供重试按钮
    replyQueue.push({
      requestId: '',
      reason: 'done',
      content: '',
      reasoning: '',
      providerId: 'p1',
      model: 'gpt-5',
    })
    fireEvent.click(screen.getByRole('button', { name: '发送' }))
    expect(await screen.findByText('模型未返回正文内容')).toBeInTheDocument()
    expect(calls[0]).toEqual({ sourceMessageId: 'msg-1', includeConversationContext: false })

    // 即使此时又划词了新引用 msg-2，点第一轮的「重试」仍须沿用 msg-1 而不串成 msg-2
    view.rerender(
      <SideAskPanel
        active
        lang="zh"
        conversationId="conv-turns"
        hasConversationContext
        defaultProviderId="p1"
        defaultModel="gpt-5"
        request={{ quote: '第二段引用', sourceMessageId: 'msg-2', nonce: 2 }}
      />,
    )
    replyQueue.push({
      requestId: '',
      reason: 'length',
      content: '被截断的解释',
      reasoning: '',
      providerId: 'p1',
      model: 'gpt-5',
    })
    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByText('被截断的解释')).toBeInTheDocument()
    expect(screen.getByText('回复已达到长度上限')).toBeInTheDocument()
    expect(calls[1].sourceMessageId).toBe('msg-1')

    // 未挂载主输入框监听时，点击「带回主对话」不得假成功变成「已带回」
    fireEvent.click(screen.getByRole('button', { name: '带回主对话' }))
    expect(screen.getByRole('button', { name: '带回主对话' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '已带回' })).toBeNull()

    // 挂载主输入框监听后，仅引用无手打问题的轮次也能带回引用上下文 + 结论
    const inserted: string[] = []
    const unsub = onComposerInsert((text) => inserted.push(text))
    try {
      fireEvent.click(screen.getByRole('button', { name: '带回主对话' }))
      expect(screen.getByRole('button', { name: '已带回' })).toBeInTheDocument()
      expect(inserted[0]).toContain('第一段引用')
      expect(inserted[0]).toContain('被截断的解释')
    } finally {
      unsub()
    }

    // 移除待发引用后继续追问第二轮：sourceMessageId 不再粘滞旧的 msg-1 / msg-2
    fireEvent.click(screen.getByRole('button', { name: '移除引用' }))
    replyQueue.push({
      requestId: '',
      reason: 'done',
      content: '第二轮回答',
      reasoning: '',
      providerId: 'p1',
      model: 'gpt-5',
    })
    const input = screen.getByLabelText('旁路提问输入框')
    fireEvent.change(input, { target: { value: '全新追问' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    expect(await screen.findByText('第二轮回答')).toBeInTheDocument()
    expect(calls[2].sourceMessageId).toBeNull()
  })

  it('aborts locally without invoking backend when stopped before stream listener is ready, and migrates/clears sessions cleanly', async () => {
    let resolveListen!: () => void
    vi.spyOn(chatApi, 'onSideAskStream').mockImplementation(async (cb) => {
      streamListener = cb
      await new Promise<void>((resolve) => { resolveListen = resolve })
      return () => {}
    })
    const streamSpy = vi.spyOn(chatApi, 'sideAskStream')

    render(
      <SideAskPanel
        active
        lang="zh"
        conversationId={null}
        draftScope="proj-1"
        defaultProviderId="p1"
        defaultModel="gpt-5"
        request={null}
      />,
    )

    const input = screen.getByLabelText('旁路提问输入框')
    fireEvent.change(input, { target: { value: '还没建连就点停止' } })
    fireEvent.keyDown(input, { key: 'Enter' })

    const stopBtn = await screen.findByRole('button', { name: '停止生成' })
    fireEvent.click(stopBtn)
    expect(stopBtn).toBeDisabled()

    await act(async () => { resolveListen() })
    expect(await screen.findByText('已停止生成')).toBeInTheDocument()
    expect(streamSpy).not.toHaveBeenCalled()

    // 欢迎页创建出新对话后，旁路记录无缝迁移到新 conversationId，删会话时一并清空
    const draftKey = sideAskSessionKeyFor(null, 'proj-1')
    const convKey = sideAskSessionKeyFor('conv-new')
    migrateSideAskSession(draftKey, convKey)
    expect(getOrCreateSideAskSession(convKey).messages).toHaveLength(2)
    expect(getOrCreateSideAskSession(draftKey).messages).toHaveLength(0)

    clearSideAskSession(convKey)
    expect(getOrCreateSideAskSession(convKey).messages).toHaveLength(0)
  })

  it('retains and invokes the UnlistenFn returned by onSideAskStream, including when disposed mid-flight', async () => {
    const unlistenFirst = vi.fn()
    const unlistenSecond = vi.fn()
    let resolveLate!: (fn: () => void) => void
    vi.spyOn(chatApi, 'onSideAskStream')
      .mockResolvedValueOnce(unlistenFirst)
      .mockImplementationOnce(() => new Promise((resolve) => { resolveLate = resolve }))

    await ensureSideAskStreamListener()
    disposeSideAskStreamListener()
    expect(unlistenFirst).toHaveBeenCalledTimes(1)

    // Disposing while subscription is still in flight must immediately unlisten once resolved
    const pending = ensureSideAskStreamListener()
    disposeSideAskStreamListener()
    resolveLate(unlistenSecond)
    await pending
    expect(unlistenSecond).toHaveBeenCalledTimes(1)
  })

  it('falls back to main model when remembered model is removed from enabled provider or provider has no selectable models', async () => {
    const { __resetSettingsCacheForTest, refreshSettingsSnapshot } = await import('../../api/settingsCache')
    const { saveLastSideAskModel } = await import('../composer/composerPreferences')
    __resetSettingsCacheForTest()
    saveLastSideAskModel({ providerId: 'p-alt', model: 'removed-model', thinkingLevel: 'low' })
    const settingsSpy = vi.spyOn(api, 'getSettings').mockResolvedValue({
      version: { epoch: 'side-ask-fallback', revision: 1 },
      settings: {
        providers: [
          {
            id: 'p1',
            name: 'Primary',
            providerType: 'openai',
            baseUrl: 'https://api.example.com',
            apiKey: 'k',
            enabled: true,
            enabledModels: ['gpt-5'],
            availableModels: ['gpt-5'],
          },
          {
            id: 'p-alt',
            name: 'Alt',
            providerType: 'openai',
            baseUrl: 'https://alt.example.com',
            apiKey: 'k',
            enabled: true,
            enabledModels: [],
            availableModels: [],
          },
        ],
      } as never,
    })
    try {
      await refreshSettingsSnapshot()
      render(
        <SideAskPanel
          active
          lang="zh"
          conversationId="conv-fallback"
          defaultProviderId="p1"
          defaultModel="gpt-5"
          defaultThinkingLevel="medium"
          request={null}
        />,
      )

      expect(screen.getByRole('button', { name: 'gpt-5' })).toBeInTheDocument()
    } finally {
      settingsSpy.mockRestore()
      __resetSettingsCacheForTest()
    }
  })
})
