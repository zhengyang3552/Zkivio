import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { bindDesktopIpc, type DesktopIpc } from '../api/environmentIpc'
import { environmentView, selectEnvironmentView, type EnvironmentView } from '../api/environmentView'
import { chatApi, chatApiFor } from './api'

vi.mock('./utils', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./utils')>()
  return { ...actual, isTauriRuntime: () => true }
})

describe('chatApi environment-scoped optimizePrompt and sideAsk commands', () => {
  let invokeMock: ReturnType<typeof vi.fn>
  let unbindIpc: (() => void) | null = null

  beforeEach(() => {
    invokeMock = vi.fn()
    const bridge: DesktopIpc = {
      invoke: invokeMock as DesktopIpc['invoke'],
      isEmbedded: () => false,
      subscribeRemoteChat: vi.fn(),
      listen: vi.fn(async () => () => {}),
      convertFileSrc: (path: string) => path,
    }
    unbindIpc = bindDesktopIpc(bridge)
    selectEnvironmentView('env-a', false)
  })

  afterEach(() => {
    unbindIpc?.()
    unbindIpc = null
    selectEnvironmentView('', true)
  })

  it('routes optimizePrompt through invokeEntity with the active environment owner', async () => {
    const viewA = environmentView()
    invokeMock.mockResolvedValueOnce('optimized text')

    const result = await chatApi.optimizePrompt('raw text', 'conv-1')

    expect(result).toBe('optimized text')
    expect(invokeMock).toHaveBeenCalledTimes(1)
    expect(invokeMock).toHaveBeenCalledWith(
      'chat_optimize_prompt',
      { text: 'raw text', conversationId: 'conv-1' },
      undefined,
      viewA,
    )
  })

  it('binds cancelSideAsk to the originating host owner and fails closed after switching environments', async () => {
    const viewA = environmentView()
    let resolveStream!: (value: {
      requestId: string
      reason: string
      content: string
      reasoning: string
      providerId: string
      model: string
    }) => void
    invokeMock.mockImplementation((cmd: string, _args: unknown, _options: unknown, owner?: EnvironmentView) => {
      if (cmd === 'chat_side_ask_stream') {
        return new Promise((resolve) => {
          resolveStream = resolve
        })
      }
      if (cmd === 'chat_side_ask_cancel') {
        return Promise.resolve(owner === viewA)
      }
      return Promise.resolve(null)
    })

    const streamPromise = chatApi.sideAskStream({
      requestId: 'req-1',
      conversationId: 'conv-1',
      messages: [{ role: 'user', content: 'hello' }],
    })

    // While still on env-a, cancelSideAsk targets env-a via its bound owner.
    await expect(chatApi.cancelSideAsk('req-1')).resolves.toBe(true)
    expect(invokeMock).toHaveBeenLastCalledWith(
      'chat_side_ask_cancel',
      { requestId: 'req-1' },
      undefined,
      viewA,
    )

    // After switching to env-b, cancelSideAsk must NOT send cancel to env-b;
    // entityInvokeFor(viewA) fails closed with AbortError.
    selectEnvironmentView('env-b', false)
    const callsBeforeSwitchCancel = invokeMock.mock.calls.length
    await expect(chatApi.cancelSideAsk('req-1')).rejects.toMatchObject({ name: 'AbortError' })
    expect(invokeMock).toHaveBeenCalledTimes(callsBeforeSwitchCancel)

    resolveStream({
      requestId: 'req-1',
      reason: 'cancelled',
      content: '',
      reasoning: '',
      providerId: 'p1',
      model: 'm1',
    })
    await expect(streamPromise).resolves.toMatchObject({ requestId: 'req-1', reason: 'cancelled' })

    // Once settled, a new explicit chatApiFor(viewB) cancel targets viewB cleanly.
    const viewB = environmentView()
    invokeMock.mockResolvedValueOnce(true)
    await expect(chatApiFor(viewB).cancelSideAsk('req-1')).resolves.toBe(true)
    expect(invokeMock).toHaveBeenLastCalledWith(
      'chat_side_ask_cancel',
      { requestId: 'req-1' },
      undefined,
      viewB,
    )
  })
})
