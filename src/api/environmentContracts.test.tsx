// @vitest-environment jsdom
import { render, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { hostKivioLinkApi } from './environmentContracts'
import { bindDesktopIpc, type DesktopIpc } from './environmentIpc'
import { installRemoteTauriBridge } from './remoteBridge'
import { useCliAccount } from './useCliAccount'

describe('hostKivioLinkApi.subscribeChanged partial failure cleanup', () => {
  let unbindIpc: (() => void) | undefined

  afterEach(() => {
    unbindIpc?.()
    unbindIpc = undefined
    Reflect.deleteProperty(window, '__TAURI_INTERNALS__')
    vi.restoreAllMocks()
  })

  it('cleans up already-registered unlisten handle when another listen() call rejects', async () => {
    Object.defineProperty(window, '__TAURI_INTERNALS__', { configurable: true, value: {} })
    const unlistenFirst = vi.fn()
    const listenMock = vi.fn()
      .mockResolvedValueOnce(unlistenFirst)
      .mockRejectedValueOnce(new Error('second listen failed'))

    unbindIpc = bindDesktopIpc({
      invoke: vi.fn(),
      isEmbedded: () => true,
      subscribeRemoteChat: vi.fn(),
      listen: listenMock as unknown as DesktopIpc['listen'],
      convertFileSrc: (p) => p,
    })

    await expect(hostKivioLinkApi.subscribeChanged(vi.fn())).rejects.toThrow('second listen failed')
    expect(unlistenFirst).toHaveBeenCalledTimes(1)
  })

  it('returns a combined cleanup that unregisters both listeners when both succeed', async () => {
    Object.defineProperty(window, '__TAURI_INTERNALS__', { configurable: true, value: {} })
    const unlistenFirst = vi.fn()
    const unlistenSecond = vi.fn()
    const listenMock = vi.fn()
      .mockResolvedValueOnce(unlistenFirst)
      .mockResolvedValueOnce(unlistenSecond)

    unbindIpc = bindDesktopIpc({
      invoke: vi.fn(),
      isEmbedded: () => true,
      subscribeRemoteChat: vi.fn(),
      listen: listenMock as unknown as DesktopIpc['listen'],
      convertFileSrc: (p) => p,
    })

    const stop = await hostKivioLinkApi.subscribeChanged(vi.fn())
    expect(unlistenFirst).not.toHaveBeenCalled()
    expect(unlistenSecond).not.toHaveBeenCalled()
    stop()
    expect(unlistenFirst).toHaveBeenCalledTimes(1)
    expect(unlistenSecond).toHaveBeenCalledTimes(1)
  })
})

describe('useCliAccount listener reset on remote bridge teardown', () => {
  class StubSocket {
    static readonly OPEN = 1
    readyState = 1
    onopen?: () => void
    onclose?: (ev: { code: number }) => void
    onmessage?: (ev: { data: string }) => void
    readonly sent: Array<Record<string, unknown>> = []
    send(raw: string) { this.sent.push(JSON.parse(raw)) }
    close() { this.readyState = 3 }
  }

  let sockets: StubSocket[] = []

  beforeEach(() => {
    sockets = []
    vi.stubGlobal('WebSocket', class extends StubSocket {
      constructor() {
        super()
        sockets.push(this)
        queueMicrotask(() => {
          this.onopen?.()
          this.onmessage?.({ data: JSON.stringify({ type: 'hello', protocolVersion: 1 }) })
        })
      }
    })
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input)
      if (url.endsWith('/auth/ws-ticket')) {
        return new Response(JSON.stringify({ ticket: 'tk' }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      return new Response(JSON.stringify(null), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      })
    }))
  })

  afterEach(() => {
    delete document.documentElement.dataset.remoteWeb
    Reflect.deleteProperty(window, '__TAURI_INTERNALS__')
    Reflect.deleteProperty(window, '__TAURI_EVENT_PLUGIN_INTERNALS__')
    vi.unstubAllGlobals()
    vi.restoreAllMocks()
  })

  function Probe({ agentId }: { agentId: string }) {
    useCliAccount(agentId)
    return null
  }

  it('resets module-level external-cli-account-updated subscription when remote bridge tears down and re-subscribes on the next bridge', async () => {
    const stop1 = installRemoteTauriBridge({
      onStatusChange: vi.fn(),
      onRevoked: vi.fn(),
    })
    const view1 = render(<Probe agentId="codex" />)
    await waitFor(() => {
      expect(sockets[0]?.sent).toContainEqual({ type: 'listen', event: 'external-cli-account-updated' })
    })
    view1.unmount()
    stop1()

    const stop2 = installRemoteTauriBridge({
      onStatusChange: vi.fn(),
      onRevoked: vi.fn(),
    })
    const view2 = render(<Probe agentId="claude" />)
    try {
      await waitFor(() => {
        expect(sockets[1]?.sent).toContainEqual({ type: 'listen', event: 'external-cli-account-updated' })
      })
    } finally {
      view2.unmount()
      stop2()
    }
  })
})
