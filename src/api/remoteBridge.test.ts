// @vitest-environment jsdom
import { Channel, convertFileSrc, invoke } from '@tauri-apps/api/core'
import { getVersion } from '@tauri-apps/api/app'
import { emit, listen } from '@tauri-apps/api/event'
import { open } from '@tauri-apps/plugin-dialog'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
  checkRemoteSession, extractRemotePolicyError, formatRemotePolicyError,
  installRemoteTauriBridge, isMutatingRpcCommand, isRemoteWebDocument, isRemoteWebSession,
  loginRemote, logoutRemote, onRemoteBridgeTeardown, parseRemotePolicyError, RemoteHttpError,
} from './remoteBridge'
import { environmentCapabilities } from './environmentView'

function json(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })
}

class TestSocket {
  static readonly CONNECTING = 0
  static readonly OPEN = 1
  static readonly instances: TestSocket[] = []
  readyState = 0
  onopen?: () => void
  onclose?: (event: { code: number }) => void
  onmessage?: (event: { data: string }) => void
  readonly sent: unknown[] = []

  constructor(readonly url: URL) {
    TestSocket.instances.push(this)
  }

  open() {
    this.readyState = TestSocket.OPEN
    this.onopen?.()
    this.deliver({ type: 'hello' })
  }

  send(frame: string) {
    this.sent.push(JSON.parse(frame))
  }

  deliver(frame: unknown) {
    this.onmessage?.({ data: JSON.stringify(frame) })
  }

  close(code = 1000) {
    this.readyState = 3
    this.onclose?.({ code })
  }
}

const fetchMock = vi.fn<(path: string, options?: RequestInit) => Promise<Response>>()
let dispose: (() => void) | undefined

beforeEach(() => {
  window.history.replaceState(null, '', '/')
  document.head.insertAdjacentHTML('beforeend', '<meta name="kivio-remote-web" content="1">')
  TestSocket.instances.length = 0
  fetchMock.mockReset()
  fetchMock.mockImplementation(async (path) => {
    if (path === '/api/v1/health') return json({ version: '4.0.7' })
    if (path === '/api/v1/auth/me' || path === '/api/v1/auth/logout') return new Response(null, { status: 204 })
    if (path === '/api/v1/auth/ws-ticket') return json({ ticket: 'test-ticket' })
    return json(null)
  })
  vi.stubGlobal('fetch', fetchMock)
  vi.stubGlobal('WebSocket', TestSocket)
})

afterEach(() => {
  dispose?.()
  dispose = undefined
  document.querySelector('meta[name="kivio-remote-web"]')?.remove()
  delete document.documentElement.dataset.remoteWeb
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

async function startBridge() {
  const onStatusChange = vi.fn()
  const onRevoked = vi.fn()
  dispose = installRemoteTauriBridge({ onStatusChange, onRevoked })
  await vi.waitFor(() => expect(TestSocket.instances).toHaveLength(1))
  return { socket: TestSocket.instances[0], onRevoked, onStatusChange }
}

describe('Remote Web Tauri bridge', () => {
  it('detects the remote gateway document from meta tag and window globals', async () => {
    expect(isRemoteWebDocument()).toBe(true)
    expect(fetchMock).not.toHaveBeenCalled()
    document.querySelector('meta[name="kivio-remote-web"]')?.remove()
    expect(isRemoteWebDocument()).toBe(false)
  })

  it('uses the cookie session and keeps pairing credentials in the login POST', async () => {
    fetchMock.mockImplementationOnce(async () => json({ version: '4.0.7' }))
      .mockImplementationOnce(async () => json({ error: 'No session' }, 401))
    await expect(checkRemoteSession()).resolves.toBe(false)
    await loginRemote('demo-code', 'Browser')
    expect(fetchMock).toHaveBeenCalledWith('/api/v1/auth/login', expect.objectContaining({
      method: 'POST', credentials: 'same-origin',
      headers: new Headers({ 'X-Remote-Client': '1', 'Content-Type': 'application/json' }),
      body: JSON.stringify({ credential: 'demo-code', deviceLabel: 'Browser' }),
    }))
    await expect(checkRemoteSession()).resolves.toBe(true)
    await logoutRemote()
    expect(fetchMock).toHaveBeenLastCalledWith('/api/v1/auth/logout', expect.objectContaining({
      method: 'POST', credentials: 'same-origin',
    }))
  })

  it('supports the real window, app and dialog SDKs and maps native file URLs', async () => {
    window.history.replaceState(null, '', '/#translator')
    await checkRemoteSession()
    await startBridge()
    expect(isRemoteWebDocument()).toBe(false)
    expect(document.documentElement.dataset.remoteWeb).toBe('1')
    expect(window.location.hash).toBe('#chat')
    const win = getCurrentWindow()
    expect(win.label).toBe('chat')
    await win.setTitle('Kivio · Browser')
    expect(document.title).toBe('Kivio · Browser')
    await expect(win.innerSize()).resolves.toMatchObject({ width: window.innerWidth, height: window.innerHeight })
    await expect(win.scaleFactor()).resolves.toBe(window.devicePixelRatio || 1)
    await expect(win.isMaximized()).resolves.toBe(false)
    await expect(win.theme()).resolves.toBe('light')
    await expect(win.startDragging()).resolves.toBeNull()
    await expect(invoke('chat_window_set_opaque', { opaque: true })).resolves.toBeNull()
    await expect(invoke('chat_window_apply_mica', { dark: false })).resolves.toBe(false)
    await expect(invoke('dock_available_editors')).resolves.toEqual([])
    await expect(invoke('chat_take_external_sends', { ownerId: 'browser' })).resolves.toEqual({
      success: true,
      requests: [],
      pendingLeased: false,
    })
    await expect(invoke('chat_ack_external_send', { ownerId: 'browser', requestId: 'req-1' })).resolves.toEqual({ success: true })
    await expect(invoke('chat_renew_external_sends', { ownerId: 'browser' })).resolves.toEqual({ success: true, renewed: 0 })
    await expect(invoke('chat_release_external_sends', { ownerId: 'browser' })).resolves.toEqual({ success: true })
    await expect(open({ directory: true })).resolves.toBeNull()
    expect(isRemoteWebSession()).toBe(true)
    await expect(getVersion()).resolves.toBe('4.0.7')
    expect(convertFileSrc('/app data/测试.png')).toBe('/api/v1/asset?path=%2Fapp%20data%2F%E6%B5%8B%E8%AF%95.png')
    expect(convertFileSrc('render/conv_1/view-id', 'kivio-preview'))
      .toBe('/api/v1/preview?path=render%2Fconv_1%2Fview-id')
    expect(fetchMock.mock.calls.some(([url]) => url.endsWith('/rpc'))).toBe(false)
  })

  it('relays subscribed events through the SDK and sends a single unlisten for the last handler', async () => {
    const { socket, onStatusChange } = await startBridge()
    expect(socket.url.pathname + socket.url.search).toBe('/ws/v1?ticket=test-ticket')
    const first = vi.fn()
    const second = vi.fn()
    const stopFirst = await listen('bots-changed', first)
    socket.open()
    expect(onStatusChange).toHaveBeenLastCalledWith('connected')
    const stopSecond = await listen('bots-changed', second)
    expect(socket.sent).toEqual([{ type: 'listen', event: 'bots-changed' }])

    socket.deliver({ type: 'tauri_event', event: 'bots-changed', payload: { count: 2 } })
    expect(first).toHaveBeenCalledWith(expect.objectContaining({ event: 'bots-changed', payload: { count: 2 } }))
    expect(second).toHaveBeenCalledTimes(1)
    await stopFirst()
    await emit('bots-changed', 'local')
    expect(first).toHaveBeenCalledTimes(1)
    expect(second).toHaveBeenLastCalledWith(expect.objectContaining({ payload: 'local' }))
    await stopSecond()
    expect(socket.sent).toEqual([
      { type: 'listen', event: 'bots-changed' }, { type: 'unlisten', event: 'bots-changed' },
    ])
    socket.deliver({ type: 'tauri_event', event: 'bots-changed', payload: 3 })
    expect(second).toHaveBeenCalledTimes(2)
  })

  it('feeds ordered events into real Tauri Channels and resets the protocol after reconnect', async () => {
    const { socket, onStatusChange } = await startBridge()
    vi.useFakeTimers()
    const onEvent = vi.fn()
    const onReset = vi.fn()
    await getCurrentWindow().listen('chat-protocol-channel-reset', onReset)
    const channel = new Channel(onEvent)
    await invoke('chat_protocol_subscribe', { channel, conversationId: 'conv_target' })
    socket.open()
    expect(onReset).not.toHaveBeenCalled()
    const event = { conversationId: 'conv_target', seq: 7 }
    socket.deliver({ type: 'chat_protocol', event })
    socket.deliver({ type: 'chat_protocol', event: { conversationId: 'conv_other' } })
    socket.deliver({ type: 'chat_protocol', event: { ...event, seq: 8 } })
    expect(onEvent.mock.calls).toEqual([[event], [{ ...event, seq: 8 }]])
    await vi.advanceTimersByTimeAsync(25_000)
    expect(socket.sent).toContainEqual({ type: 'ping', ts: expect.any(Number) })
    socket.close()
    expect(onStatusChange).toHaveBeenLastCalledWith('reconnecting')
    await vi.advanceTimersByTimeAsync(999)
    expect(TestSocket.instances).toHaveLength(1)
    await vi.advanceTimersByTimeAsync(1)
    const next = TestSocket.instances[1]
    next.open()
    expect(onReset).toHaveBeenCalledTimes(1)
    expect(next.sent).toContainEqual({ type: 'listen', event: 'chat-protocol-channel-reset' })
    const replacement = vi.fn()
    const newChannel = new Channel(replacement)
    await invoke('chat_protocol_subscribe', { channel: JSON.stringify(newChannel).slice(1, -1) })
    next.deliver({ type: 'chat_protocol', event })
    expect(replacement.mock.calls).toEqual([[event]])
    expect(onEvent).toHaveBeenCalledTimes(2)
  })

  it('attaches a stable command ID on same-origin writes and never retries on lost replies', async () => {
    await startBridge()
    fetchMock.mockRejectedValueOnce(new TypeError('connection lost'))
    await expect(invoke('chat_cancel_stream', { conversationId: 'thread' })).rejects.toThrow('确认')
    const writes = fetchMock.mock.calls.filter(([path]) => path.endsWith('/rpc'))
    expect(writes).toHaveLength(1)
    const options = writes[0][1]!
    const id = new Headers(options.headers).get('X-Kivio-Command-Id')
    expect(id).toBeTruthy()
    expect(JSON.parse(String(options.body))).toEqual({
      cmd: 'chat_cancel_stream', args: { conversationId: 'thread' }, commandId: id,
    })
  })

  it('never treats a proxy page as a successful mutation or sends it again', async () => {
    await startBridge()
    fetchMock.mockResolvedValueOnce(new Response('<html>Offline</html>', { headers: { 'Content-Type': 'text/html' } }))
    await expect(invoke('chat_cancel_stream', { conversationId: 'thread' })).rejects.toThrow('确认')
    expect(fetchMock.mock.calls.filter(([path]) => path.endsWith('/rpc'))).toHaveLength(1)
  })

  it('posts regular RPCs, preserves Tauri errors and stops reconnects when authentication fails', async () => {
    const { socket, onRevoked } = await startBridge()
    vi.useFakeTimers()
    socket.open()
    fetchMock.mockResolvedValueOnce(json({ rows: [{ id: 'a' }] }))
      .mockResolvedValueOnce(json({ error: { kind: 'version_conflict' } }, 400))
      .mockResolvedValueOnce(json({ error: 'Session revoked' }, 401))
    await expect(invoke('chat_get_conversations', { limit: 1 })).resolves.toEqual({ rows: [{ id: 'a' }] })
    expect(fetchMock).toHaveBeenLastCalledWith('/api/v1/rpc', expect.objectContaining({
      method: 'POST', credentials: 'same-origin',
      headers: new Headers({ 'X-Remote-Client': '1', 'Content-Type': 'application/json' }),
      body: JSON.stringify({ cmd: 'chat_get_conversations', args: { limit: 1 } }),
    }))
    await expect(invoke('save_settings')).rejects.toEqual({ kind: 'version_conflict' })
    await expect(invoke('get_settings')).rejects.toBe('Session revoked')
    expect(onRevoked).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(30_000)
    expect(TestSocket.instances).toHaveLength(1)
  })

  it('ends the browser session when the host revokes the WebSocket', async () => {
    const { socket, onRevoked } = await startBridge()
    vi.useFakeTimers()
    socket.open()
    socket.deliver({ type: 'session_revoked', reason: 'revoked' })
    expect(onRevoked).toHaveBeenCalledTimes(1)
    expect(socket.readyState).toBe(3)
    await vi.advanceTimersByTimeAsync(30_000)
    expect(TestSocket.instances).toHaveLength(1)
  })

  it('tracks visualViewport metrics on narrow viewports and cleans up on dispose', async () => {
    const originalInnerWidth = window.innerWidth
    const originalInnerHeight = window.innerHeight
    const originalVisualViewport = window.visualViewport
    const listeners = new Map<string, Set<EventListener>>()
    const fakeViewport = {
      width: 390,
      height: 500,
      offsetTop: 12,
      addEventListener: (name: string, fn: EventListener) => {
        const set = listeners.get(name) ?? new Set()
        set.add(fn)
        listeners.set(name, set)
      },
      removeEventListener: (name: string, fn: EventListener) => {
        listeners.get(name)?.delete(fn)
      },
    }
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: 390 })
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 844 })
    Object.defineProperty(window, 'visualViewport', { configurable: true, value: fakeViewport })
    try {
      await startBridge()
      expect(document.documentElement.style.getPropertyValue('--kv-vvh')).toBe('500px')
      expect(document.documentElement.style.getPropertyValue('--kv-vvt')).toBe('12px')
      expect(document.documentElement.dataset.keyboardOpen).toBe('1')

      fakeViewport.height = 844
      fakeViewport.offsetTop = 0
      for (const fn of listeners.get('resize') ?? []) fn(new Event('resize'))
      expect(document.documentElement.style.getPropertyValue('--kv-vvh')).toBe('844px')
      expect(document.documentElement.dataset.keyboardOpen).toBeUndefined()

      dispose?.()
      dispose = undefined
      expect(document.documentElement.style.getPropertyValue('--kv-vvh')).toBe('')
      expect(document.documentElement.style.getPropertyValue('--kv-vvt')).toBe('')
      expect(document.documentElement.dataset.keyboardOpen).toBeUndefined()
    } finally {
      Object.defineProperty(window, 'innerWidth', { configurable: true, value: originalInnerWidth })
      Object.defineProperty(window, 'innerHeight', { configurable: true, value: originalInnerHeight })
      Object.defineProperty(window, 'visualViewport', { configurable: true, value: originalVisualViewport })
    }
  })

  it('probes zombie sockets on foreground resume and refreshes conversations after reconnect', async () => {
    const { socket } = await startBridge()
    vi.useFakeTimers()
    const onConversationsChanged = vi.fn()
    await listen('chat-conversations-changed', onConversationsChanged)
    socket.open()
    expect(onConversationsChanged).not.toHaveBeenCalled()

    Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'visible' })
    document.dispatchEvent(new Event('visibilitychange'))
    expect(socket.sent).toContainEqual({ type: 'ping', ts: expect.any(Number) })

    // No pong arrives within 2.5s -> force close and immediately reconnect without waiting for onclose.
    await vi.advanceTimersByTimeAsync(2500)
    expect(socket.readyState).toBe(3)
    expect(TestSocket.instances).toHaveLength(2)
    TestSocket.instances[1].open()
    expect(onConversationsChanged).toHaveBeenCalledTimes(1)
  })

  it('reconnects immediately when zombie socket close() never emits onclose and resets stuck CONNECTING sockets', async () => {
    const { socket, onStatusChange } = await startBridge()
    vi.useFakeTimers()
    socket.open()
    const silentClose = vi.fn(() => {
      // Simulate iOS/Android half-open TCP where close() does not fire onclose promptly.
      socket.readyState = 2
    })
    socket.close = silentClose

    window.dispatchEvent(new Event('online'))
    await vi.advanceTimersByTimeAsync(2500)
    expect(silentClose).toHaveBeenCalledTimes(1)
    expect(onStatusChange).toHaveBeenLastCalledWith('reconnecting')
    expect(TestSocket.instances).toHaveLength(2)

    // Leave the new socket stuck in CONNECTING for >= 2.5s, then come online again.
    const stuck = TestSocket.instances[1]
    expect(stuck.readyState).toBe(TestSocket.CONNECTING)
    await vi.advanceTimersByTimeAsync(2600)
    window.dispatchEvent(new Event('online'))
    await vi.waitFor(() => expect(TestSocket.instances).toHaveLength(3))
    expect(stuck.readyState).toBe(3)
  })

  it('supports multiple concurrent chat_protocol_subscribe channels keyed by channel id', async () => {
    const { socket } = await startBridge()
    socket.open()
    const onConvA = vi.fn()
    const onConvB = vi.fn()
    const onAll = vi.fn()
    await invoke('chat_protocol_subscribe', { channel: new Channel(onConvA), conversationId: 'conv_a' })
    await invoke('chat_protocol_subscribe', { channel: new Channel(onConvB), conversationId: 'conv_b' })
    await invoke('chat_protocol_subscribe', { channel: new Channel(onAll) })

    const evA = { conversationId: 'conv_a', seq: 1 }
    const evB = { conversationId: 'conv_b', seq: 2 }
    socket.deliver({ type: 'chat_protocol', event: evA })
    socket.deliver({ type: 'chat_protocol', event: evB })

    expect(onConvA.mock.calls).toEqual([[evA]])
    expect(onConvB.mock.calls).toEqual([[evB]])
    expect(onAll.mock.calls).toEqual([[evA], [evB]])
  })

  it('routes SVG and AVIF files to chat_save_pasted_attachment instead of chat_save_pasted_image', async () => {
    await startBridge()
    const rpcCalls: Array<{ cmd: string; name: unknown }> = []
    fetchMock.mockImplementation(async (path, options) => {
      if (path === '/api/v1/rpc') {
        const body = JSON.parse(String(options?.body ?? '{}')) as { cmd: string; args?: Record<string, unknown> }
        rpcCalls.push({ cmd: body.cmd, name: body.args?.name })
        return json({ success: true, path: `/tmp/kivio-chat-paste/paste-${String(body.args?.name ?? 'file')}` })
      }
      if (path === '/api/v1/auth/ws-ticket') return json({ ticket: 'test-ticket' })
      return json(null)
    })

    const clickSpy = vi.spyOn(HTMLInputElement.prototype, 'click').mockImplementation(function (this: HTMLInputElement) {
      const files = [
        new File([new Uint8Array([1, 2, 3])], 'raster.png', { type: 'image/png' }),
        new File(['<svg></svg>'], 'vector.svg', { type: 'image/svg+xml' }),
        new File([new Uint8Array([4, 5, 6])], 'modern.avif', { type: 'image/avif' }),
      ]
      Object.defineProperty(this, 'files', { configurable: true, value: files })
      this.dispatchEvent(new Event('change'))
    })
    try {
      const picked = await open({ multiple: true })
      expect(picked).toEqual([
        '/tmp/kivio-chat-paste/paste-raster.png',
        '/tmp/kivio-chat-paste/paste-vector.svg',
        '/tmp/kivio-chat-paste/paste-modern.avif',
      ])
      expect(rpcCalls).toEqual([
        { cmd: 'chat_save_pasted_image', name: 'raster.png' },
        { cmd: 'chat_save_pasted_attachment', name: 'vector.svg' },
        { cmd: 'chat_save_pasted_attachment', name: 'modern.avif' },
      ])
    } finally {
      clickSpy.mockRestore()
    }
  })

  it('does not prematurely cancel file picks on focus while waiting for slow mobile media selections', async () => {
    await startBridge()
    vi.useFakeTimers()
    fetchMock.mockImplementation(async (path, options) => {
      if (path === '/api/v1/rpc') {
        const body = JSON.parse(String(options?.body ?? '{}')) as { cmd: string; args?: Record<string, unknown> }
        return json({ success: true, path: `/tmp/kivio-chat-paste/paste-${String(body.args?.name ?? 'file')}` })
      }
      if (path === '/api/v1/auth/ws-ticket') return json({ ticket: 'test-ticket' })
      return json(null)
    })

    let activeInput: HTMLInputElement | undefined
    const origCreateElement = document.createElement.bind(document)
    const createSpy = vi.spyOn(document, 'createElement').mockImplementation(((tagName: string, options?: ElementCreationOptions) => {
      const el = origCreateElement(tagName, options)
      if (tagName.toLowerCase() === 'input') {
        activeInput = el as HTMLInputElement
      }
      return el
    }) as typeof document.createElement)
    const clickSpy = vi.spyOn(HTMLInputElement.prototype, 'click').mockImplementation(() => {})
    try {
      const pending = open({ multiple: false })
      expect(activeInput).toBeDefined()
      window.dispatchEvent(new Event('focus'))
      // Previously a 400ms focus timeout dropped slow iCloud/HEIC files; at 1000ms it must still wait.
      await vi.advanceTimersByTimeAsync(1000)
      vi.useRealTimers()
      const slowFile = new File([new Uint8Array([1, 2, 3])], 'icloud.heic', { type: 'image/heic' })
      Object.defineProperty(activeInput, 'files', { configurable: true, value: [slowFile] })
      activeInput!.dispatchEvent(new Event('change'))
      await expect(pending).resolves.toBe('/tmp/kivio-chat-paste/paste-icloud.heic')

      // Explicit cancel resolves null immediately.
      const cancelled = open({ multiple: false })
      activeInput!.dispatchEvent(new Event('cancel'))
      await expect(cancelled).resolves.toBeNull()
    } finally {
      createSpy.mockRestore()
      clickSpy.mockRestore()
    }
  })

  it('bridges plugin:dialog|open to a browser file picker and uploads images and documents', async () => {
    await startBridge()
    fetchMock.mockImplementation(async (path, options) => {
      if (path === '/api/v1/rpc') {
        const body = JSON.parse(String(options?.body ?? '{}')) as { cmd: string; args?: Record<string, unknown> }
        if (body.cmd === 'chat_save_pasted_image') {
          return json({ success: true, path: '/tmp/kivio-chat-paste/paste-photo.png' })
        }
        if (body.cmd === 'chat_save_pasted_attachment') {
          return json({ success: true, path: '/tmp/kivio-chat-paste/paste-doc.txt' })
        }
      }
      if (path === '/api/v1/auth/ws-ticket') return json({ ticket: 'test-ticket' })
      return json(null)
    })

    const clickSpy = vi.spyOn(HTMLInputElement.prototype, 'click').mockImplementation(function (this: HTMLInputElement) {
      const files = [
        new File([new Uint8Array([1, 2, 3])], 'photo.png', { type: 'image/png' }),
        new File(['hello'], 'notes.txt', { type: 'text/plain' }),
      ]
      Object.defineProperty(this, 'files', { configurable: true, value: files })
      this.dispatchEvent(new Event('change'))
    })
    try {
      const picked = await open({ multiple: true })
      expect(picked).toEqual([
        '/tmp/kivio-chat-paste/paste-photo.png',
        '/tmp/kivio-chat-paste/paste-doc.txt',
      ])
    } finally {
      clickSpy.mockRestore()
    }
  })

  it('parses structured 403 policy errors with actionable guidance while preserving legacy 403 compatibility', async () => {
    const { socket } = await startBridge()
    socket.open()
    fetchMock
      .mockResolvedValueOnce(json({
        ok: false,
        error: 'Desktop only',
        code: 'local_only',
        message: 'Desktop only',
        requiredTier: 'local_physical_only',
      }, 403))
      .mockResolvedValueOnce(json({
        ok: false,
        error: 'Local admin required',
        code: 'local_admin_only',
        message: 'Local admin required',
        requiredTier: 'local_admin_only',
      }, 403))
      .mockResolvedValueOnce(json({
        ok: false,
        error: 'DPoP full device required',
        code: 'requires_full_device',
        message: 'DPoP full device required',
        requiredTier: 'owner_full_device',
      }, 403))
      .mockResolvedValueOnce(json({
        ok: false,
        error: 'rootPath cannot point inside app_data_dir',
        code: 'policy_denied',
        message: 'rootPath cannot point inside app_data_dir',
      }, 403))
      .mockResolvedValueOnce(json({ ok: false, error: 'Unavailable' }, 403))

    const localOnly = await invoke('lens_capture').catch(e => e)
    expect(localOnly).toBeInstanceOf(RemoteHttpError)
    const localOnlyErr = localOnly as RemoteHttpError
    expect(localOnlyErr).toMatchObject({
      status: 403,
      code: 'local_only',
      requiredTier: 'local_physical_only',
    })
    expect(localOnlyErr.message).toContain('本机桌面窗口')
    expect(extractRemotePolicyError(localOnlyErr)).toEqual({
      code: 'local_only',
      requiredTier: 'local_physical_only',
      rawMessage: 'Desktop only',
    })

    const localAdmin = await invoke('remote_web_reset_master_token').catch(e => e)
    expect(localAdmin).toBeInstanceOf(RemoteHttpError)
    const localAdminErr = localAdmin as RemoteHttpError
    expect(localAdminErr).toMatchObject({
      status: 403,
      code: 'local_admin_only',
      requiredTier: 'local_admin_only',
    })
    expect(localAdminErr.message).toContain('宿主机本机管理端')

    const fullDevice = await invoke('save_settings', {}).catch(e => e)
    expect(fullDevice).toBeInstanceOf(RemoteHttpError)
    const fullDeviceErr = fullDevice as RemoteHttpError
    expect(fullDeviceErr).toMatchObject({
      status: 403,
      code: 'requires_full_device',
      requiredTier: 'owner_full_device',
    })
    expect(fullDeviceErr.message).toContain('Cookie')
    expect(fullDeviceErr.message).toContain('DPoP')
    expect(fullDeviceErr.message).toContain('Kivio Link')
    expect(formatRemotePolicyError(extractRemotePolicyError(fullDeviceErr)!, { lang: 'en' })).toContain('DPoP')

    const policyDenied = await invoke('chat_create_project', { rootPath: '/app_data' }).catch(e => e)
    expect(policyDenied).toBeInstanceOf(RemoteHttpError)
    const policyDeniedErr = policyDenied as RemoteHttpError
    expect(policyDeniedErr).toMatchObject({
      status: 403,
      code: 'policy_denied',
    })
    expect(policyDeniedErr.requiredTier).toBeUndefined()
    expect(policyDeniedErr.message).toContain('rootPath cannot point inside app_data_dir')

    // Legacy unstructured 403 without `code` remains backward compatible.
    expect(parseRemotePolicyError({ ok: false, error: 'Unavailable' })).toBeNull()
    await expect(invoke('dock_fs_list')).rejects.toBe('Unavailable')
  })

  it('tracks sessionTier from WS hello and falls back to session_basic on same-origin Cookie bridge', async () => {
    const { socket } = await startBridge()
    expect(environmentCapabilities()).toEqual({
      sessionTier: 'session_basic',
      hostPhysicalTools: false,
    })
    socket.readyState = TestSocket.OPEN
    socket.onopen?.()
    socket.deliver({ type: 'hello', protocolVersion: 1, sessionTier: 'scoped' })
    expect(environmentCapabilities()).toEqual({
      sessionTier: 'scoped',
      hostPhysicalTools: false,
    })
    dispose?.()
    dispose = undefined
    expect(environmentCapabilities()).toEqual({
      sessionTier: 'local_admin',
      hostPhysicalTools: true,
    })
  })

  it('preserves restricted sessionTier across WebSocket reconnects on sessionSource bridge', () => {
    const onStatusChange = vi.fn()
    const onRevoked = vi.fn()
    const listeners = new Set<() => void>()
    const frameListeners = new Set<(frame: Record<string, unknown>) => void>()
    let currentSession: {
      environmentId: string
      httpBaseUrl: string
      sessionTier: 'scoped'
      hostPhysicalTools: boolean
      invokeRpc: ReturnType<typeof vi.fn>
      sendFrame: ReturnType<typeof vi.fn>
      subscribeFrames: (fn: (frame: Record<string, unknown>) => void) => () => void
    } | null = {
      environmentId: 'env-scoped',
      httpBaseUrl: 'https://example.test',
      sessionTier: 'scoped',
      hostPhysicalTools: false,
      invokeRpc: vi.fn(),
      sendFrame: vi.fn(),
      subscribeFrames(fn) {
        frameListeners.add(fn)
        return () => { frameListeners.delete(fn) }
      },
    }
    const notify = () => { for (const fn of listeners) fn() }

    dispose = installRemoteTauriBridge({
      onStatusChange,
      onRevoked,
      sessionSource: {
        getEditorOwner: () => 'env-scoped',
        getEditorSession: () => currentSession,
        waitForEditorSession: async () => currentSession!,
        subscribeEditorSession(fn) {
          listeners.add(fn)
          return () => { listeners.delete(fn) }
        },
        resolveAssetUrl: () => null,
      },
    })

    expect(environmentCapabilities()).toEqual({
      sessionTier: 'scoped',
      hostPhysicalTools: false,
    })

    // Simulate transient WS drop (reconnecting) on the same environment:
    // tier must stay 'scoped' instead of temporarily escalating to 'owner_full_device'.
    currentSession = null
    notify()
    expect(onStatusChange).toHaveBeenLastCalledWith('reconnecting')
    expect(environmentCapabilities()).toEqual({
      sessionTier: 'scoped',
      hostPhysicalTools: false,
    })
  })

  it('defaults unconnected remote environments to conservative session_basic before hello arrives', () => {
    const onStatusChange = vi.fn()
    const onRevoked = vi.fn()
    dispose = installRemoteTauriBridge({
      onStatusChange,
      onRevoked,
      sessionSource: {
        getEditorOwner: () => 'env-initial-unconnected',
        getEditorSession: () => null,
        waitForEditorSession: async () => {
          throw new Error('offline')
        },
        subscribeEditorSession: () => () => {},
        resolveAssetUrl: () => null,
      },
    })
    expect(environmentCapabilities()).toEqual({
      sessionTier: 'session_basic',
      hostPhysicalTools: false,
    })
  })

  it('keeps read-only RPC commands free of mutation command IDs while preserving write receipts', () => {
    for (const cmd of [
      'dock_fs_page',
      'dock_fs_list',
      'automation_list',
      'automation_get',
      'automation_validate',
      'automation_runs_list',
      'automation_run_get',
      'automation_active_run',
      'workspace_board_snapshot',
      'notes_list',
      'notes_read',
      'kb_list_libraries',
      'device_notifications',
      'device_push_key',
      'bot_groups',
      'bots_open_page_preview',
      'media_station_reference',
      'kivio_command_status',
      'plugins_list',
      'dock_terminal_write',
      'dock_terminal_resize',
    ]) {
      expect(isMutatingRpcCommand(cmd), cmd).toBe(false)
    }
    for (const cmd of [
      'chat_send_message',
      'chat_stop_run',
      'chat_consent_run',
      'bot_group_post',
      'automation_save',
      'automation_cancel_run',
      'market_install',
      'dock_fs_write',
      'dock_git_commit',
      'save_settings',
    ]) {
      expect(isMutatingRpcCommand(cmd), cmd).toBe(true)
    }
  })

  it('guards stop() against deleting newer __TAURI_INTERNALS__ or resetting sessionTier on overlapping remounts and notifies teardown listeners', async () => {
    const teardowns = vi.fn()
    const offTeardown = onRemoteBridgeTeardown(teardowns)
    try {
      const stopFirst = installRemoteTauriBridge({
        onStatusChange: vi.fn(),
        onRevoked: vi.fn(),
      })
      await vi.waitFor(() => expect(TestSocket.instances).toHaveLength(1))
      const firstInternals = (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
      const firstEventInternals = (window as unknown as Record<string, unknown>).__TAURI_EVENT_PLUGIN_INTERNALS__
      expect(teardowns).toHaveBeenCalledTimes(0)

      // Second bridge installs before the first bridge's deferred microtask stop() runs.
      const stopSecond = installRemoteTauriBridge({
        onStatusChange: vi.fn(),
        onRevoked: vi.fn(),
        authorizeHeaders: async () => ({ Authorization: 'DPoP tok' }),
      })
      await vi.waitFor(() => expect(TestSocket.instances).toHaveLength(2))
      const secondInternals = (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
      const secondEventInternals = (window as unknown as Record<string, unknown>).__TAURI_EVENT_PLUGIN_INTERNALS__
      expect(secondInternals).not.toBe(firstInternals)
      expect(secondEventInternals).not.toBe(firstEventInternals)
      expect(teardowns).toHaveBeenCalledTimes(1)
      expect(environmentCapabilities()).toEqual({
        sessionTier: 'owner_full_device',
        hostPhysicalTools: false,
      })

      // Late stopFirst() must NOT delete the second bridge's globals or reset its tier/dataset!
      stopFirst()
      expect((window as unknown as Record<string, unknown>).__TAURI_INTERNALS__).toBe(secondInternals)
      expect((window as unknown as Record<string, unknown>).__TAURI_EVENT_PLUGIN_INTERNALS__).toBe(secondEventInternals)
      expect(document.documentElement.dataset.remoteWeb).toBe('1')
      expect(environmentCapabilities()).toEqual({
        sessionTier: 'owner_full_device',
        hostPhysicalTools: false,
      })
      expect(teardowns).toHaveBeenCalledTimes(1)

      // Stopping the active second bridge DOES clean up globals, reset capabilities, and notify teardown.
      stopSecond()
      expect('__TAURI_INTERNALS__' in window).toBe(false)
      expect('__TAURI_EVENT_PLUGIN_INTERNALS__' in window).toBe(false)
      expect(document.documentElement.dataset.remoteWeb).toBeUndefined()
      expect(environmentCapabilities()).toEqual({
        sessionTier: 'local_admin',
        hostPhysicalTools: true,
      })
      expect(teardowns).toHaveBeenCalledTimes(2)
    } finally {
      offTeardown()
    }
  })
})
