vi.mock('./composer/ComposerEditor', () => import('./composer/ComposerEditor.testSupport'))
import { selectEnvironmentView } from '../api/environmentView'
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { useState } from 'react'
import { describe, expect, it } from 'vitest'
import { vi } from 'vitest'
import { useMessageQueue } from './hooks/useMessageQueue'
import { chatApi } from './api'
import type { Conversation, PendingAttachment } from './types'
import { InputBar } from './InputBar'
import { insertTextIntoComposer } from './composerInsert'
import { draftKey, getComposerDraft, migrateNewChatDraft, setComposerDraft } from './composerDraft'
import { i18n } from '../components/i18n'

vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }))
vi.mock('@tauri-apps/api/webview', () => ({
  getCurrentWebview: () => ({ onDragDropEvent: () => Promise.resolve(() => {}) }),
}))
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onFocusChanged: () => Promise.resolve(() => {}) }),
}))
vi.mock('../api/tauri', () => ({ api: {}, isTauriRuntime: () => false }))
vi.mock('./api', () => ({
  chatApi: {
    steerMessage: vi.fn().mockResolvedValue(true),
    getProjects: () => Promise.resolve([]),
    listExternalCliSlashCommands: () => Promise.resolve({ commands: [] }),
  },
}))

/** 复现欢迎页→对话页切换：onSend 在同一次提交里把 InputBar 卸载。 */
function UnmountOnSend({ conversationId }: { conversationId: string }) {
  const [show, setShow] = useState(true)
  if (!show) return null
  return <InputBar onSend={() => setShow(false)} conversationId={conversationId} />
}

/** 复现首条「回到这里」：消息页输入框在回填信号发出后切成欢迎页输入框。 */
function RewindFirstMessage({ conversationId, content = '原始首条消息', attachments = [], onSend = () => {} }: {
  conversationId: string
  content?: string
  attachments?: PendingAttachment[]
  onSend?: (content: string, attachments: PendingAttachment[]) => void
}) {
  const [hasMessage, setHasMessage] = useState(true)
  const inputBar = <InputBar onSend={onSend} conversationId={conversationId} />
  return (
    <>
      <button
        type="button"
        onClick={() => {
          setHasMessage(false)
          insertTextIntoComposer(content, attachments)
        }}
      >
        回到这里
      </button>
      {hasMessage ? (
        <>
          <div data-testid="message-list" />
          {inputBar}
        </>
      ) : (
        <div data-testid="empty-hero">
          <InputBar onSend={onSend} conversationId={conversationId} layout="inline" />
        </div>
      )}
    </>
  )
}

describe('InputBar 发送清草稿', () => {
  it('routes Escape from the editor to the current stop action', () => {
    const stopWaiting = vi.fn()
    const stopGeneration = vi.fn()
    const props = { onSend: () => {}, onStopBackgroundWait: stopWaiting, onCancel: stopGeneration }
    const { rerender } = render(<InputBar {...props} />)
    fireEvent.keyDown(document.body, { key: 'Escape' })
    expect(stopWaiting).not.toHaveBeenCalled()
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Escape' })
    expect(stopWaiting).toHaveBeenCalledTimes(1)
    rerender(<InputBar {...props} cancelVisible />)
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Escape' })
    expect(stopGeneration).toHaveBeenCalledTimes(1)
    expect(stopWaiting).toHaveBeenCalledTimes(1)
  })

  it.each(['enter', 'button'])('running %s queues without inserting and clears the draft', async (trigger) => {
    const onSend = vi.fn().mockResolvedValue(true)
    function RunningComposer() {
      const queue = useMessageQueue({ onSendMessage: onSend, onRestoreToComposer: vi.fn() })
      return <InputBar disabled cancelVisible onCancel={() => {}} onSend={onSend}
        conversationId={`direct-steer-${trigger}`}
        onSendWhileRunning={(content, attachments) => queue.commands.sendWhileRunning(
          { id: 'running' } as Conversation, content, attachments,
        )} />
    }
    vi.mocked(chatApi.steerMessage).mockClear()
    render(<RunningComposer />)
    const input = screen.getByRole('textbox')
    fireEvent.change(input, { target: { value: '继续，但先检查测试' } })
    if (trigger === 'enter') fireEvent.keyDown(input, { key: 'Enter' })
    else fireEvent.click(screen.getByRole('button', { name: '发送' }))
    expect(chatApi.steerMessage).not.toHaveBeenCalled()
    expect(input).toHaveValue('')
    expect(onSend).not.toHaveBeenCalled()
  })

  it('swaps Enter and Ctrl/Cmd+Enter between queue and steer and updates running hints', () => {
    const onSendWhileRunning = vi.fn()
    const { rerender } = render(
      <InputBar
        disabled
        cancelVisible
        onCancel={() => {}}
        onSend={() => {}}
        conversationId="running-key-map"
        onSendWhileRunning={onSendWhileRunning}
        runningSubmitMode="queue"
        canSteerWhileRunning
      />,
    )
    const input = screen.getByRole('textbox')
    expect(input.getAttribute('placeholder')).toContain('Enter 排队')
    expect(input.getAttribute('placeholder')).toContain('引导当前运行')

    fireEvent.change(input, { target: { value: '默认回车排队' } })
    expect(screen.getByRole('button', { name: '发送' }).getAttribute('title')).toContain('加入队列（Enter）')
    fireEvent.keyDown(input, { key: 'Enter' })
    expect(onSendWhileRunning).toHaveBeenLastCalledWith('默认回车排队', [], undefined, 'queue')

    fireEvent.change(input, { target: { value: 'Ctrl回车引导' } })
    fireEvent.keyDown(input, { key: 'Enter', ctrlKey: true })
    expect(onSendWhileRunning).toHaveBeenLastCalledWith('Ctrl回车引导', [], undefined, 'steer')

    fireEvent.change(input, { target: { value: 'Cmd回车引导' } })
    fireEvent.keyDown(input, { key: 'Enter', metaKey: true })
    expect(onSendWhileRunning).toHaveBeenLastCalledWith('Cmd回车引导', [], undefined, 'steer')

    rerender(
      <InputBar
        disabled
        cancelVisible
        onCancel={() => {}}
        onSend={() => {}}
        conversationId="running-key-map"
        onSendWhileRunning={onSendWhileRunning}
        runningSubmitMode="steer"
        canSteerWhileRunning
      />,
    )
    expect(input.getAttribute('placeholder')).toContain('Enter 引导当前运行')

    fireEvent.change(input, { target: { value: '切换后回车引导' } })
    expect(screen.getByRole('button', { name: '发送' }).getAttribute('title')).toContain('引导当前运行（Enter）')
    fireEvent.keyDown(input, { key: 'Enter' })
    expect(onSendWhileRunning).toHaveBeenLastCalledWith('切换后回车引导', [], undefined, 'steer')

    fireEvent.change(input, { target: { value: '切换后Ctrl回车排队' } })
    fireEvent.keyDown(input, { key: 'Enter', ctrlKey: true })
    expect(onSendWhileRunning).toHaveBeenLastCalledWith('切换后Ctrl回车排队', [], undefined, 'queue')

    fireEvent.change(input, { target: { value: '切换后点按钮引导' } })
    fireEvent.click(screen.getByRole('button', { name: '发送' }))
    expect(onSendWhileRunning).toHaveBeenLastCalledWith('切换后点按钮引导', [], undefined, 'steer')

    rerender(
      <InputBar
        disabled
        cancelVisible
        onCancel={() => {}}
        onSend={() => {}}
        conversationId="running-key-map"
        onSendWhileRunning={onSendWhileRunning}
        runningSubmitMode="steer"
        canSteerWhileRunning={false}
      />,
    )
    expect(input.getAttribute('placeholder')).toBe(i18n.zh.chatRunningPlaceholderQueueOnly)
  })

  it('appends an inserted reference exactly once without remounting', () => {
    render(<InputBar onSend={() => {}} conversationId="insert-once" />)
    fireEvent.change(screen.getByRole('textbox'), { target: { value: 'existing draft' } })
    act(() => insertTextIntoComposer('@reference'))
    expect(screen.getByRole('textbox')).toHaveValue('existing draft @reference')
    expect(getComposerDraft('insert-once')?.input).toBe('existing draft @reference')
  })

  it('falls back to loaded prompts when older input history cannot be read', async () => {
    render(<InputBar onSend={() => {}} conversationId="history-offline" inputHistory={['available']} onLoadInputHistory={async () => null} />)
    const input = screen.getByRole('textbox')
    await act(async () => { fireEvent.keyDown(input, { key: 'ArrowUp' }) })
    expect(input).toHaveValue('available')
  })

  it('revokes pending input history as soon as the send button starts a submission', async () => {
    let resolveHistory!: (history: string[]) => void
    let resolveSend!: (accepted: boolean) => void
    render(<InputBar conversationId="history-send" onSend={() => new Promise<boolean>(done => { resolveSend = done })}
      onLoadInputHistory={() => new Promise<string[]>(done => { resolveHistory = done })} />)
    const input = screen.getByRole('textbox')
    fireEvent.change(input, { target: { value: 'sending draft' } })
    fireEvent.keyDown(input, { key: 'ArrowUp' })
    fireEvent.click(screen.getByRole('button', { name: '发送' }))
    await act(async () => resolveHistory(['wrong old prompt']))
    expect(input).toHaveValue('sending draft')
    await act(async () => resolveSend(false))
  })

  it('loads older prompts on demand and restores the draft after browsing', async () => {
    const load = vi.fn(async () => ['old outside window', 'recent'])
    render(<InputBar onSend={() => {}} conversationId="lazy-history" inputHistory={['recent']} onLoadInputHistory={load} />)
    const input = screen.getByRole('textbox')
    fireEvent.change(input, { target: { value: 'draft' } })
    expect(load).not.toHaveBeenCalled()
    await act(async () => { fireEvent.keyDown(input, { key: 'ArrowUp' }) })
    expect(input).toHaveValue('recent')
    fireEvent.keyDown(input, { key: 'ArrowUp' })
    expect(input).toHaveValue('old outside window')
    fireEvent.keyDown(input, { key: 'ArrowDown' })
    fireEvent.keyDown(input, { key: 'ArrowDown' })
    expect(input).toHaveValue('draft')
    expect(load).toHaveBeenCalledTimes(1)
  })

  it('does not replace new typing or another draft with a delayed history read', async () => {
    let resolve!: (history: string[]) => void
    const load = () => new Promise<string[]>(done => { resolve = done })
    const { rerender } = render(<InputBar onSend={() => {}} conversationId="lazy-history-a" onLoadInputHistory={load} />)
    const input = screen.getByRole('textbox')
    fireEvent.keyDown(input, { key: 'ArrowUp' })
    fireEvent.change(input, { target: { value: 'typed while loading' } })
    await act(async () => resolve(['old']))
    expect(input).toHaveValue('typed while loading')
    fireEvent.keyDown(input, { key: 'ArrowUp' })
    rerender(<InputBar onSend={() => {}} conversationId="lazy-history-b" />)
    await act(async () => resolve(['wrong conversation']))
    expect(input).toHaveValue('')
  })

  it('does not write the outgoing input into the target when editing and switching share a commit', () => {
    setComposerDraft('batched-draft-a', { input: 'A draft', quotes: [], attachments: [] })
    setComposerDraft('batched-draft-b', { input: 'B draft', quotes: [], attachments: [] })
    const { rerender } = render(<InputBar onSend={() => {}} conversationId="batched-draft-a" />)
    act(() => {
      fireEvent.change(screen.getByRole('textbox'), { target: { value: 'A edited' } })
      rerender(<InputBar onSend={() => {}} conversationId="batched-draft-b" />)
    })
    expect(screen.getByRole('textbox')).toHaveValue('B draft')
    expect(getComposerDraft('batched-draft-b')?.input).toBe('B draft')
  })
  it('keeps typing between a committed draft migration and the deferred conversation render', () => {
    setComposerDraft(draftKey(null), { input: '', quotes: [], attachments: [] })
    const { rerender } = render(<InputBar onSend={() => {}} />)
    fireEvent.change(screen.getByRole('textbox'), { target: { value: 'first' } })
    migrateNewChatDraft(draftKey(null), 'deferred-creation')
    fireEvent.change(screen.getByRole('textbox'), { target: { value: 'first and latest' } })
    rerender(<InputBar onSend={() => {}} conversationId="deferred-creation" />)
    expect(screen.getByRole('textbox')).toHaveValue('first and latest')
    expect(getComposerDraft('deferred-creation')?.input).toBe('first and latest')
    expect(getComposerDraft(draftKey(null))).toBeUndefined()
  })
  it('显示自定义编辑菜单，拦截原生菜单且不冒泡到全局', () => {
    const blockContextMenu = vi.fn((event: Event) => event.preventDefault())
    document.addEventListener('contextmenu', blockContextMenu)
    try {
      render(<InputBar onSend={() => {}} conversationId="composer-context-menu" />)
      const event = new MouseEvent('contextmenu', { bubbles: true, cancelable: true })
      fireEvent(screen.getByRole('textbox'), event)
      expect(event.defaultPrevented).toBe(true)
      expect(blockContextMenu).not.toHaveBeenCalled()
      expect(screen.getByRole('menuitem', { name: '粘贴' })).toBeVisible()
    } finally {
      document.removeEventListener('contextmenu', blockContextMenu)
    }
  })

  it('回到首条消息后，原文会进入新挂载的欢迎页输入框', () => {
    render(<RewindFirstMessage conversationId="c-rewind-first-message" />)

    fireEvent.click(screen.getByRole('button', { name: '回到这里' }))

    expect(screen.getByTestId('empty-hero')).toBeInTheDocument()
    expect(screen.getByRole('textbox')).toHaveValue('原始首条消息')
  })

  it('回到首条消息时保留已有草稿，再追加被撤回的原文', () => {
    render(<RewindFirstMessage conversationId="c-rewind-with-draft" />)
    fireEvent.change(screen.getByRole('textbox'), { target: { value: '已有草稿' } })

    fireEvent.click(screen.getByRole('button', { name: '回到这里' }))

    expect(screen.getByRole('textbox')).toHaveValue('已有草稿 原始首条消息')
  })

  it.each(['question', ''])('restores both images across composer remount and resends them with %j', async (content) => {
    const attachments: PendingAttachment[] = [
      { id: 'a1', type: 'image', name: 'one.png', path: 'C:/chat/att_one.png' },
      { id: 'a2', type: 'image', name: 'two.png', path: 'C:/chat/att_two.png' },
    ]
    const onSend = vi.fn()
    render(<RewindFirstMessage conversationId={`rewind-images-${content}`} content={content} attachments={attachments} onSend={onSend} />)
    fireEvent.click(screen.getByRole('button', { name: '回到这里' }))
    expect(screen.getByRole('textbox')).toHaveValue(content)
    expect(screen.getAllByRole('button', { name: '移除' })).toHaveLength(2)
    fireEvent.click(screen.getByRole('button', { name: '发送' }))
    await waitFor(() => expect(onSend).toHaveBeenCalledWith(`${content}[图片 #1][图片 #2]`, attachments, expect.any(Object)))
  })

  it('restores message references as image chips and resends them only once', async () => {
    const image: PendingAttachment = { id: 'restored', type: 'image', name: 'one.png', path: 'C:/chat/att_one.png' }
    const onSend = vi.fn()
    render(<RewindFirstMessage conversationId="rewind-image-reference" content="对比[Image #1]的样式"
      attachments={[image]} onSend={onSend} />)

    fireEvent.click(screen.getByRole('button', { name: '回到这里' }))
    expect(screen.getByRole('textbox')).toHaveValue('对比的样式')
    fireEvent.click(screen.getByRole('button', { name: '发送' }))
    await waitFor(() => expect(onSend).toHaveBeenCalledWith('对比[图片 #1]的样式', [image], expect.any(Object)))
  })

  it('keeps restored images with their draft when switching conversations', async () => {
    const image: PendingAttachment = { id: 'restored', type: 'image', name: 'one.png', path: 'C:/chat/att_one.png' }
    const onSend = vi.fn()
    const { rerender } = render(<InputBar onSend={onSend} conversationId="rewind-switch" />)
    fireEvent.change(screen.getByRole('textbox'), { target: { value: 'existing draft' } })
    act(() => insertTextIntoComposer('restored question', [image]))
    expect(screen.getByRole('button', { name: '移除' })).toBeVisible()
    rerender(<InputBar onSend={onSend} conversationId="other-conversation" />)
    expect(screen.queryByRole('button', { name: '移除' })).toBeNull()
    rerender(<InputBar onSend={onSend} conversationId="rewind-switch" />)
    expect(screen.getByRole('textbox')).toHaveValue('existing draft restored question')
    expect(screen.getByRole('button', { name: '移除' })).toBeVisible()
    fireEvent.click(screen.getByRole('button', { name: '发送' }))
    await waitFor(() => expect(onSend).toHaveBeenCalledWith('existing draft restored question[图片 #1]', [image], expect.any(Object)))
  })

  it('上下键遍历用户历史，跳过空文字并恢复未发送草稿', () => {
    render(<InputBar onSend={() => {}} conversationId="history-draft" inputHistory={['第一条', '', '第二条']} />)
    const textarea = screen.getByRole('textbox') as HTMLTextAreaElement
    fireEvent.change(textarea, { target: { value: '未发送草稿' } })
    fireEvent.keyDown(textarea, { key: 'ArrowUp' })
    expect(textarea).toHaveValue('第二条')
    expect(textarea.selectionStart).toBe(textarea.value.length)
    expect(textarea.selectionEnd).toBe(textarea.value.length)
    fireEvent.keyDown(textarea, { key: 'ArrowUp' })
    fireEvent.keyDown(textarea, { key: 'ArrowUp' })
    expect(textarea).toHaveValue('第一条')
    expect(textarea.selectionStart).toBe(textarea.value.length)
    fireEvent.keyDown(textarea, { key: 'ArrowDown' })
    expect(textarea).toHaveValue('第二条')
    fireEvent.keyDown(textarea, { key: 'ArrowDown' })
    expect(textarea).toHaveValue('未发送草稿')
    expect(textarea.selectionStart).toBe(textarea.value.length)
  })

  it('多行正文、选区、修饰键和输入法不触发历史', () => {
    render(<InputBar onSend={() => {}} conversationId="history-keys" inputHistory={['历史']} />)
    const textarea = screen.getByRole('textbox') as HTMLTextAreaElement
    fireEvent.change(textarea, { target: { value: '第一行\n第二行' } })
    textarea.setSelectionRange(2, 2)
    fireEvent.keyDown(textarea, { key: 'ArrowUp' })
    expect(textarea).toHaveValue('第一行\n第二行')
    textarea.setSelectionRange(0, 2)
    fireEvent.keyDown(textarea, { key: 'ArrowUp' })
    expect(textarea).toHaveValue('第一行\n第二行')
    textarea.setSelectionRange(0, 0)
    fireEvent.keyDown(textarea, { key: 'ArrowUp', shiftKey: true })
    fireEvent.keyDown(textarea, { key: 'ArrowUp', isComposing: true })
    fireEvent.keyDown(textarea, { key: 'ArrowUp', keyCode: 229 })
    expect(textarea).toHaveValue('第一行\n第二行')
    fireEvent.keyDown(textarea, { key: 'ArrowUp' })
    expect(textarea).toHaveValue('历史')
  })

  it('修改历史后可发送，切换会话不会继续浏览旧会话历史', async () => {
    const onSend = vi.fn()
    const { rerender } = render(<InputBar onSend={onSend} conversationId="history-edit" inputHistory={['旧消息']} />)
    const textarea = screen.getByRole('textbox')
    fireEvent.keyDown(textarea, { key: 'ArrowUp' })
    fireEvent.change(textarea, { target: { value: '修改后重发' } })
    fireEvent.keyDown(textarea, { key: 'Enter' })
    await waitFor(() => expect(textarea).toHaveValue(''))
    expect(onSend).toHaveBeenCalledWith('修改后重发', [], expect.any(Object))
    fireEvent.keyDown(textarea, { key: 'ArrowUp' })
    rerender(<InputBar onSend={onSend} conversationId="history-other" inputHistory={['另一会话']} />)
    fireEvent.keyDown(textarea, { key: 'ArrowUp' })
    expect(textarea).toHaveValue('另一会话')
    fireEvent.keyDown(textarea, { key: 'ArrowDown' })
    expect(textarea).toHaveValue('')
  })

  it('onSend 同一提交内卸载 InputBar 时，草稿 store 也被清空（欢迎页首发竞态）', async () => {
    render(<UnmountOnSend conversationId="c-draft-race" />)
    const textarea = screen.getByPlaceholderText(i18n.zh.chatComposerPlaceholder)
    fireEvent.change(textarea, { target: { value: '我右键无法创建txt文件了' } })
    expect(getComposerDraft(draftKey('c-draft-race'))?.input).toBe('我右键无法创建txt文件了')

    fireEvent.keyDown(textarea, { key: 'Enter' })

    // 卸载丢弃了 setInput('') 与写回 effect —— 只有 handleSend 里的同步清 store 能保证这条。
    expect(screen.queryByPlaceholderText(i18n.zh.chatComposerPlaceholder)).not.toBeInTheDocument()
    await waitFor(() => {
      expect(getComposerDraft(draftKey('c-draft-race'))).toBeUndefined()
    })
  })

  it('retains the uploaded attachment on its owner when switching during a send', async ({ onTestFinished }) => {
    onTestFinished(() => selectEnvironmentView('', true))
    selectEnvironmentView('A')
    const aKey = draftKey('same')
    const image: PendingAttachment = { id: 'a-image', name: 'a.png', path: '/host-a/a.png', type: 'image' }
    let finish!: (accepted: boolean) => void
    const pending = new Promise<boolean>((resolve) => { finish = resolve })
    const mounted = render(<InputBar conversationId="same" onSend={(_content, _files, options) => {
      options?.onAccepted?.()
      return pending
    }} />)
    act(() => insertTextIntoComposer('only A', [image]))
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' })
    await waitFor(() => expect(getComposerDraft(aKey)).toBeUndefined())
    act(() => selectEnvironmentView('B'))
    mounted.unmount()
    expect(getComposerDraft(draftKey('same'))).toBeUndefined()
    expect(getComposerDraft(aKey)).toMatchObject({
      input: expect.stringContaining('only A'),
      attachments: [expect.objectContaining({ path: image.path })],
      attachmentError: expect.any(String),
    })
    selectEnvironmentView('A')
    setComposerDraft(aKey, { input: 'new input', attachments: [], quotes: [] })
    await act(async () => { finish(false) })
    expect(getComposerDraft(aKey)?.input).toBe('new input')
  })

  it('发送未被接受时保留输入草稿', async () => {
    render(<InputBar onSend={() => Promise.resolve(false)} conversationId="c-send-rejected" />)
    const textarea = screen.getByPlaceholderText(i18n.zh.chatComposerPlaceholder)
    fireEvent.change(textarea, { target: { value: '不要丢掉这条消息' } })
    fireEvent.keyDown(textarea, { key: 'Enter' })

    await waitFor(() => expect(textarea).not.toHaveAttribute('aria-busy', 'true'))
    expect(textarea).toHaveValue('不要丢掉这条消息')
    expect(getComposerDraft(draftKey('c-send-rejected'))?.input).toBe('不要丢掉这条消息')
  })

  it('onAccepted 之后若发送失败且输入仍空，把原文回填', async () => {
    render(
      <InputBar
        conversationId="c-accepted-then-fail"
        onSend={(_content, _attachments, options) => {
          options?.onAccepted?.()
          return Promise.resolve(false)
        }}
      />,
    )
    const textarea = screen.getByPlaceholderText(i18n.zh.chatComposerPlaceholder)
    fireEvent.change(textarea, { target: { value: '发送失败也要回来' } })
    fireEvent.keyDown(textarea, { key: 'Enter' })

    await waitFor(() => expect(textarea).toHaveValue('发送失败也要回来'))
    expect(getComposerDraft(draftKey('c-accepted-then-fail'))?.input).toBe('发送失败也要回来')
  })

  it('onAccepted 之后用户已开始打下一句，失败不覆盖新输入', async () => {
    let finishSend!: (accepted: boolean) => void
    const send = new Promise<boolean>((resolve) => {
      finishSend = resolve
    })
    render(
      <InputBar
        conversationId="c-typed-after-accept"
        onSend={(_content, _attachments, options) => {
          options?.onAccepted?.()
          return send
        }}
      />,
    )
    const textarea = screen.getByPlaceholderText(i18n.zh.chatComposerPlaceholder)
    fireEvent.change(textarea, { target: { value: '第一句' } })
    fireEvent.keyDown(textarea, { key: 'Enter' })
    await waitFor(() => expect(textarea).toHaveValue(''))

    fireEvent.change(textarea, { target: { value: '已经在打下一句' } })
    await waitFor(() => {
      expect(getComposerDraft(draftKey('c-typed-after-accept'))?.input).toBe('已经在打下一句')
    })
    await act(async () => { finishSend(false) })

    expect(textarea).toHaveValue('已经在打下一句')
    expect(getComposerDraft(draftKey('c-typed-after-accept'))?.input).toBe('已经在打下一句')
  })

  it('消息进入发送流程后立即清空，不等待整轮生成 Promise 完成', async () => {
    let resolveGeneration!: (accepted: boolean) => void
    let generationFinished = false
    const generation = new Promise<boolean>((resolve) => {
      resolveGeneration = (accepted) => {
        generationFinished = true
        resolve(accepted)
      }
    })
    render(
      <InputBar
        conversationId="c-accepted-early"
        onSend={(_content, _attachments, options) => {
          options?.onAccepted?.()
          return generation
        }}
      />,
    )
    const textarea = screen.getByPlaceholderText(i18n.zh.chatComposerPlaceholder)
    fireEvent.change(textarea, { target: { value: '发出后马上清空' } })
    fireEvent.keyDown(textarea, { key: 'Enter' })

    await waitFor(() => expect(textarea).toHaveValue(''))
    expect(textarea).not.toHaveAttribute('aria-busy', 'true')
    expect(generationFinished).toBe(false)

    await act(async () => { resolveGeneration(true) })
  })

  it('发送中占位草稿迁移到新会话 id 后，成功时清理迁移后的草稿', async () => {
    let resolveSend!: (accepted: boolean) => void
    const send = new Promise<boolean>((resolve) => { resolveSend = resolve })
    const { rerender } = render(<InputBar onSend={() => send} conversationId={null} />)
    const textarea = screen.getByPlaceholderText(i18n.zh.chatComposerPlaceholder)
    fireEvent.change(textarea, { target: { value: '首条消息' } })
    fireEvent.keyDown(textarea, { key: 'Enter' })

    migrateNewChatDraft(draftKey(undefined), 'c-created-after-send')
    rerender(<InputBar onSend={() => send} conversationId="c-created-after-send" />)
    expect(textarea).toHaveValue('首条消息')
    await act(async () => { resolveSend(true) })

    await waitFor(() => expect(textarea).toHaveValue(''))
    expect(getComposerDraft(draftKey('c-created-after-send'))).toBeUndefined()
  })

  it('等待发送时切到已有草稿的会话，不会清掉新会话草稿', async () => {
    let resolveSend!: (accepted: boolean) => void
    const send = new Promise<boolean>((resolve) => { resolveSend = resolve })
    setComposerDraft(draftKey('c-own-draft'), {
      input: '另一条会话自己的草稿',
      quotes: [],
      attachments: [],
    })
    const { rerender } = render(<InputBar onSend={() => send} conversationId="c-sending" />)
    const textarea = screen.getByPlaceholderText(i18n.zh.chatComposerPlaceholder)
    fireEvent.change(textarea, { target: { value: '正在发送的消息' } })
    fireEvent.keyDown(textarea, { key: 'Enter' })

    rerender(<InputBar onSend={() => send} conversationId="c-own-draft" />)
    await waitFor(() => expect(textarea).toHaveValue('另一条会话自己的草稿'))
    await act(async () => { resolveSend(true) })

    expect(textarea).toHaveValue('另一条会话自己的草稿')
    expect(getComposerDraft(draftKey('c-own-draft'))?.input).toBe('另一条会话自己的草稿')
  })

  it('onAccepted 后切到另一会话且发送失败时，恢复原会话草稿而不覆盖当前会话输入', async () => {
    let resolveSend!: (accepted: boolean) => void
    const send = new Promise<boolean>((resolve) => { resolveSend = resolve })
    const onSend = (_content: string, _attachments: PendingAttachment[], options?: { onAccepted?: () => void }) => {
      options?.onAccepted?.()
      return send
    }
    const { rerender } = render(<InputBar onSend={onSend} conversationId="c-origin" />)
    const textarea = screen.getByPlaceholderText(i18n.zh.chatComposerPlaceholder)
    fireEvent.change(textarea, { target: { value: '原会话失败消息' } })
    fireEvent.keyDown(textarea, { key: 'Enter' })
    await waitFor(() => expect(textarea).toHaveValue(''))

    // 用户切到会话 B 并输入新内容
    rerender(<InputBar onSend={onSend} conversationId="c-other" />)
    fireEvent.change(textarea, { target: { value: '会话 B 的新输入' } })
    await waitFor(() => expect(getComposerDraft(draftKey('c-other'))?.input).toBe('会话 B 的新输入'))

    // 原会话发送前置失败（not_committed）
    await act(async () => { resolveSend(false) })

    // 会话 B 的当前输入不能被污染，且原会话草稿必须恢复到 draft store
    expect(textarea).toHaveValue('会话 B 的新输入')
    expect(getComposerDraft(draftKey('c-other'))?.input).toBe('会话 B 的新输入')
    expect(getComposerDraft(draftKey('c-origin'))?.input).toBe('原会话失败消息')

    // 切回原会话时可以看到被恢复的草稿
    rerender(<InputBar onSend={onSend} conversationId="c-origin" />)
    expect(textarea).toHaveValue('原会话失败消息')
  })

  it('欢迎页内联 InputBar 首发卸载切换到底栏 InputBar 后失败：空输入时恢复，已输入新词时不覆盖', async () => {
    let finishFirst!: (accepted: boolean) => void
    const firstPromise = new Promise<boolean>((resolve) => { finishFirst = resolve })

    function WelcomeToActiveComposer({ conversationId, pending }: { conversationId: string; pending: Promise<boolean> }) {
      const [hero, setHero] = useState(true)
      const handleSend = (_content: string, _files: PendingAttachment[], options?: { onAccepted?: () => void }) => {
        options?.onAccepted?.()
        setHero(false)
        return pending
      }
      return hero ? (
        <div data-testid="hero-slot">
          <InputBar key="inline" layout="inline" conversationId={conversationId} onSend={handleSend} />
        </div>
      ) : (
        <div data-testid="bottom-slot">
          <InputBar key="bottom" conversationId={conversationId} onSend={handleSend} />
        </div>
      )
    }

    // 场景 1：切到底栏后用户尚未输入新内容，发送失败应通过 store 恢复到新挂载的底栏 InputBar
    const first = render(<WelcomeToActiveComposer conversationId="c-hero-restore" pending={firstPromise} />)
    fireEvent.change(screen.getByRole('textbox'), { target: { value: '欢迎页首条失败消息' } })
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' })
    await waitFor(() => expect(screen.getByTestId('bottom-slot')).toBeInTheDocument())
    expect(screen.getByRole('textbox')).toHaveValue('')

    await act(async () => { finishFirst(false) })
    await waitFor(() => expect(screen.getByRole('textbox')).toHaveValue('欢迎页首条失败消息'))
    expect(getComposerDraft(draftKey('c-hero-restore'))?.input).toBe('欢迎页首条失败消息')
    first.unmount()

    // 场景 2：切到底栏后用户已开始输入新内容，旧 inline InputBar 卸载后的失败回调不得覆盖新输入
    let finishSecond!: (accepted: boolean) => void
    const secondPromise = new Promise<boolean>((resolve) => { finishSecond = resolve })
    render(<WelcomeToActiveComposer conversationId="c-hero-typed" pending={secondPromise} />)
    fireEvent.change(screen.getByRole('textbox'), { target: { value: '将被放弃的旧消息' } })
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' })
    await waitFor(() => expect(screen.getByTestId('bottom-slot')).toBeInTheDocument())
    fireEvent.change(screen.getByRole('textbox'), { target: { value: '底栏里刚打的新问题' } })
    await waitFor(() => expect(getComposerDraft(draftKey('c-hero-typed'))?.input).toBe('底栏里刚打的新问题'))

    await act(async () => { finishSecond(false) })
    expect(screen.getByRole('textbox')).toHaveValue('底栏里刚打的新问题')
    expect(getComposerDraft(draftKey('c-hero-typed'))?.input).toBe('底栏里刚打的新问题')
  })
})

it('keeps separate welcome drafts for projects on one device and migrates only the committed one', () => {
  const editor = (projectId?: string, conversationId?: string) =>
    <InputBar projectId={projectId} conversationId={conversationId} onSend={() => false} />
  const { rerender } = render(editor('alpha'))
  const input = () => screen.getByRole('textbox')
  fireEvent.change(input(), { target: { value: 'alpha only' } })
  rerender(editor('beta'))
  expect(input()).toHaveValue('')
  fireEvent.change(input(), { target: { value: 'beta only' } })
  rerender(editor('alpha'))
  expect(input()).toHaveValue('alpha only')
  const key = draftKey(null, undefined, { projectId: 'alpha' })
  act(() => { migrateNewChatDraft(key, 'alpha-created', { projectId: 'alpha' }) })
  rerender(editor('alpha', 'alpha-created'))
  expect(input()).toHaveValue('alpha only')
  rerender(editor('beta'))
  expect(input()).toHaveValue('beta only')
  rerender(editor('alpha'))
  expect(input()).toHaveValue('')
})
