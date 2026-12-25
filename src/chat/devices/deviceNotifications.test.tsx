import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { listen } from '@tauri-apps/api/event'
import * as envContracts from '../../api/environmentContracts'
import { invokeOnEnvironment, showDeviceNotification, type EnvironmentRegistry } from '../../environment-runtime/public/index'
import { pruneBrowserPush } from '../../api/browserPush'
import { getNotices } from '../../components/appNoticeStore'
import { createDeviceInbox, type DeviceNotice } from './deviceNotifications'

vi.mock('@tauri-apps/api/event', async original => ({
  ...await original<typeof import('@tauri-apps/api/event')>(), listen: vi.fn(),
}))

vi.mock('../../environment-runtime/public/index', async original => ({
  ...await original<typeof import('../../environment-runtime/public/index')>(),
  invokeOnEnvironment: vi.fn(), showDeviceNotification: vi.fn(),
}))

const notice = (id: string): DeviceNotice => ({
  id, conversationId: 'shared', title: 'private details', kind: 'completed', createdAt: Date.now(), read: false,
})

function host() {
  const frames = new Set<(value: unknown) => void>()
  const session = {
    sendFrame: vi.fn(),
    subscribeFrames(callback: (value: unknown) => void) {
      frames.add(callback)
      return () => frames.delete(callback)
    },
  }
  return {
    session, items: [] as DeviceNotice[], notificationsEnabled: true,
    changed: () => frames.forEach(listener => listener({ type: 'tauri_event', event: 'device-notifications-changed' })),
  }
}

function setup(primaryLocalEnvironmentId: string | null = null) {
  const services = new Map([['a', host()], ['b', host()]])
  const a = services.get('a')!
  const b = services.get('b')!
  let reconcile = () => {}
  const registry = {
    subscribe(listener: () => void) { reconcile = listener; return () => {} },
    getSnapshot: () => ({
      primaryLocalEnvironmentId,
      entries: [...services.keys()].map(environmentId => ({ enabled: true, target: { label: environmentId, environmentId } })),
      states: Object.fromEntries([...services.keys()].map(id => [id, { phase: 'connected' }])),
    }),
    getSupervisor: (id: string) => ({ getSession: () => services.get(id)!.session }),
    isEmbeddedPrimaryLocal: () => false,
  } as unknown as EnvironmentRegistry
  const read = vi.fn()
  vi.mocked(invokeOnEnvironment).mockImplementation(async (id, command, args) => {
    const peer = services.get(id)!
    if (command === 'device_notifications_read') {
      read(id, args?.ids)
      peer.items = peer.items.map(item => (args?.ids as string[]).includes(item.id) ? { ...item, read: true } : item)
      return
    }
    if (command !== 'device_notifications') throw new Error(command)
    return { items: peer.items, unread: peer.items.filter(n => !n.read).length, notificationsEnabled: peer.notificationsEnabled }
  })
  const inbox = createDeviceInbox()
  const navigate = vi.fn()
  inbox.view({ environmentId: 'a', zh: false, navigate })
  return { a, b, navigate, registry, inbox, read, replace: (next: ReturnType<typeof host>) => { services.set('a', next); reconcile() } }
}

beforeEach(() => {
  vi.spyOn(document, 'hasFocus').mockReturnValue(false)
  vi.mocked(showDeviceNotification).mockResolvedValue(true)
})
afterEach(() => {
  vi.resetAllMocks()
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
  localStorage.clear()
  delete document.documentElement.dataset.remoteWeb
  history.replaceState(null, '', '/')
})

describe('device inbox', () => {
  it('opens a cold or focused notification only through the selected host inbox, ignoring a supplied conversation', async () => {
    document.documentElement.dataset.remoteWeb = '1'
    history.replaceState(null, '', '/?env=b#chat?kivio-notice=ref')
    const serviceWorker = Object.assign(new EventTarget(), { getRegistrations: async () => [] })
    vi.stubGlobal('navigator', { serviceWorker })
    const { a, b, inbox, registry, navigate } = setup()
    a.items = [{ ...notice('ref'), conversationId: 'on-a' }]
    b.items = [{ ...notice('ref'), conversationId: 'on-b' }]
    const stop = inbox.start(registry)
    await vi.waitFor(() => expect(navigate).toHaveBeenCalledWith({ kind: 'conversation', environmentId: 'b', id: 'on-b' }))
    expect(location.hash).toBe('#chat')
    const dispatch = (id: string) => serviceWorker.dispatchEvent(new MessageEvent('message', {
      origin: location.origin,
      source: { scriptURL: location.origin + '/kivio-push.js' } as ServiceWorker,
      data: { type: 'kivio-notice-open', environmentId: 'a', id, conversationId: 'forged' },
    }))
    dispatch('unknown')
    await Promise.resolve()
    expect(navigate).toHaveBeenCalledTimes(1)
    dispatch('ref')
    await vi.waitFor(() => expect(navigate).toHaveBeenLastCalledWith({ kind: 'conversation', environmentId: 'a', id: 'on-a' }))
    stop()
  })

  it('registers separate scopes per VAPID key, avoids duplicate alerts, and revokes on disable and sign-out', async () => {
    document.documentElement.dataset.remoteWeb = '1'
    const registrations = new Map<string, ReturnType<typeof createWorker>>()
    const revoked = vi.fn()
    function createWorker(scope: string) {
      return {
        scope: location.origin + scope, active: { state: 'activated' },
        pushManager: {
          getSubscription: async () => ({ endpoint: scope, unsubscribe: () => revoked(scope) }),
          subscribe: vi.fn(async () => ({ toJSON: () => ({ endpoint: scope }) })),
        },
        getNotifications: async () => [],
        unregister: () => registrations.delete(scope),
      }
    }
    const serviceWorker = Object.assign(new EventTarget(), {
      getRegistrations: async () => [...registrations.values()],
      getRegistration: async (scope: string) => registrations.get(scope),
      register: vi.fn(async (_script, { scope }) => {
        const reg = createWorker(scope)
        const existing = reg.pushManager.getSubscription
        let created = false
        reg.pushManager.getSubscription = vi.fn(async () => {
          if (created) return existing()
          created = true
          return null!
        })
        registrations.set(scope, reg)
        return reg
      }),
    })
    vi.stubGlobal('navigator', { serviceWorker })
    vi.stubGlobal('Notification', { permission: 'granted' })
    vi.stubGlobal('PushManager', class {})
    const { a, b, registry, inbox } = setup()
    const rpc = vi.mocked(invokeOnEnvironment)
    const base = rpc.getMockImplementation()!
    rpc.mockImplementation(async (id, command, args) => {
      if (command === 'device_push_key') return { publicKey: btoa('\x04' + id.repeat(64)) }
      if (command.startsWith('device_push_')) return
      return base(id, command, args)
    })
    const stop = inbox.start(registry)
    await vi.waitFor(() => expect(registrations.size).toBe(2))
    for (const id of ['a', 'b']) {
      const scope = '/kivio-push/' + id + '/'
      expect(rpc).toHaveBeenCalledWith(id, 'device_push_subscribe', { subscription: { endpoint: scope }, zh: false })
      expect(registrations.get(scope)!.pushManager.subscribe).toHaveBeenCalledWith({
        userVisibleOnly: true, applicationServerKey: Uint8Array.from([4, ...Array(64).fill(id.charCodeAt(0))]),
      })
    }
    a.items = [notice('new')]
    a.changed()
    b.notificationsEnabled = false
    b.changed()
    await vi.waitFor(() => expect(rpc).toHaveBeenCalledWith('b', 'device_push_unsubscribe', { endpoint: '/kivio-push/b/' }))
    expect(showDeviceNotification).not.toHaveBeenCalled()
    stop()
    expect(registrations.size).toBe(1)
    await pruneBrowserPush(new Set())
    expect(registrations.size).toBe(0)
    expect(revoked).toHaveBeenCalledTimes(2)
  })

  it('seeds history silently, notifies once across tabs without titles, and follows remote read receipts', async () => {
    const { a, b, inbox, registry } = setup()
    a.items = [notice('old')]
    const second = createDeviceInbox()
    second.view({ environmentId: 'b', zh: false, navigate: vi.fn() })
    const stop = inbox.start(registry)
    const stopSecond = second.start(registry)
    await vi.waitFor(() => expect(second.snapshot().unread).toBe(1))
    expect(showDeviceNotification).not.toHaveBeenCalled()
    b.notificationsEnabled = false
    a.items = [notice('new'), ...a.items]
    b.items = [notice('new')]
    a.changed()
    a.changed()
    b.changed()
    await vi.waitFor(() => expect(inbox.snapshot().unread).toBe(3))
    expect(showDeviceNotification).toHaveBeenCalledTimes(1)
    expect(showDeviceNotification).toHaveBeenCalledWith('Kivio · a', 'Reply ready', {
      environmentId: 'a', conversationId: 'shared', id: 'new',
    })
    await second.mark('a', ['old', 'new'])
    a.changed()
    await vi.waitFor(() => expect(inbox.snapshot().unread).toBe(1))
    stop()
    stopSecond()
    expect(b.session.sendFrame).toHaveBeenLastCalledWith({ type: 'unlisten', event: 'device-notifications-changed' })
  })

  it('marks only the active host and visible conversation when focus returns, never a new unseen event', async () => {
    const { inbox, registry, a, b, navigate, read } = setup()
    a.items = [notice('same')]
    b.items = [notice('same')]
    inbox.view({ environmentId: 'a', conversationId: 'shared', navigate, zh: true })
    const stop = inbox.start(registry)
    await vi.waitFor(() => expect(inbox.snapshot().unread).toBe(2))
    expect(read).not.toHaveBeenCalled()
    vi.mocked(document.hasFocus).mockReturnValue(true)
    window.dispatchEvent(new Event('focus'))
    await vi.waitFor(() => expect(inbox.snapshot().unread).toBe(1))
    expect(read).toHaveBeenCalledTimes(1)
    expect(read).toHaveBeenCalledWith('a', ['same'])
    vi.mocked(document.hasFocus).mockReturnValue(false)
    a.items = [notice('later'), ...a.items]
    a.changed()
    await vi.waitFor(() => expect(inbox.snapshot().unread).toBe(2))
    expect(read).toHaveBeenCalledTimes(1)
    stop()
  })

  it('drops late responses from a replaced connection and keeps last data during a transient fetch error', async () => {
    const { a, inbox, registry, replace } = setup()
    const stop = inbox.start(registry)
    await vi.waitFor(() => expect(inbox.snapshot().feeds.size).toBe(2))
    let resolve!: (snapshot: unknown) => void
    vi.mocked(invokeOnEnvironment).mockImplementationOnce(() => new Promise(done => { resolve = done }))
    a.changed()
    const current = host()
    current.items = [notice('current')]
    replace(current)
    await vi.waitFor(() => expect(inbox.snapshot().unread).toBe(1))
    resolve({ unread: 0, items: [] })
    vi.mocked(invokeOnEnvironment).mockRejectedValueOnce(new Error('offline'))
    current.changed()
    await new Promise(done => setTimeout(done, 0))
    expect(inbox.snapshot().feeds.get('a')?.items[0]?.id).toBe('current')
    expect(showDeviceNotification).not.toHaveBeenCalled()
    stop()
  })

  it('only offers the newly arrived remote conversation in a focused window, never an older page', async () => {
    const { b, registry, inbox, navigate } = setup()
    vi.mocked(document.hasFocus).mockReturnValue(true)
    b.items = [notice('old')]
    const stop = inbox.start(registry)
    await vi.waitFor(() => expect(inbox.snapshot().unread).toBe(1))
    b.items = [notice('new'), { ...notice('older page'), createdAt: 1, conversationId: 'other' }]
    b.changed()
    await vi.waitFor(() => expect(getNotices()).toHaveLength(1))
    expect(showDeviceNotification).not.toHaveBeenCalled()
    getNotices()[0]?.onAction?.()
    expect(navigate).toHaveBeenCalledWith({ kind: 'conversation', id: 'shared', environmentId: 'b' })
    expect(getNotices()).toHaveLength(0)
    stop()
  })

  it('checks native click targets even when the desktop uses a standalone primary daemon', async () => {
    const { b, registry, inbox, navigate } = setup('a')
    vi.mocked(listen).mockResolvedValue(() => {})
    b.items = [notice('ref')]
    const stop = inbox.start(registry)
    await vi.waitFor(() => expect(inbox.snapshot().feeds.size).toBe(2))
    const open = vi.mocked(listen).mock.calls.find(([name]) => name === 'device-notification-open')![1]
    const click = (environmentId: string, conversationId: string) => open({
      event: 'device-notification-open', id: 1, payload: { environmentId, conversationId, id: 'ref' },
    })
    click('a', 'shared')
    click('b', 'other')
    expect(navigate).not.toHaveBeenCalled()
    click('b', 'shared')
    expect(navigate).toHaveBeenCalledWith({ kind: 'conversation', id: 'shared', environmentId: 'b' })
    stop()
    click('b', 'shared')
    expect(navigate).toHaveBeenCalledTimes(1)
  })

  it('opens a browser notification on its own device without prompting or exposing the topic title', async () => {
    const { b, registry, inbox, navigate } = setup()
    vi.mocked(showDeviceNotification).mockResolvedValue(false)
    const create = vi.fn()
    const request = vi.fn()
    vi.stubGlobal('Notification', class {
      static permission = 'granted'
      static requestPermission = request
      constructor(title: string, options: object) { create(this, title, options) }
      close() {}
    })
    vi.spyOn(window, 'focus').mockImplementation(() => {})
    const stop = inbox.start(registry)
    await vi.waitFor(() => expect(inbox.snapshot().feeds.size).toBe(2))
    b.items = [notice('event')]
    b.changed()
    await vi.waitFor(() => expect(create).toHaveBeenCalledTimes(1))
    const [[notification, title, { body }]] = create.mock.calls
    expect({ title, body }).toEqual({ title: 'Kivio · b', body: 'Reply ready' })
    notification.onclick()
    expect(navigate).toHaveBeenCalledWith({ kind: 'conversation', id: 'shared', environmentId: 'b' })
    expect(request).not.toHaveBeenCalled()
    stop()
  })

  it('publishes a global pending-device approval notice once per thumbprint and jumps to Remote Access settings', async () => {
    vi.spyOn(envContracts, 'safeIsTauriRuntime').mockReturnValue(true)
    let subscribed = false
    let emitHostChanged: (snap: envContracts.KivioLinkHostSnapshot) => void = () => {}
    vi.spyOn(envContracts.hostKivioLinkApi, 'subscribeChanged').mockImplementation(async (handler) => {
      subscribed = true
      emitHostChanged = handler
      return () => { subscribed = false; emitHostChanged = () => {} }
    })
    const { registry, inbox } = setup()
    inbox.view({ environmentId: 'a', zh: true, navigate: vi.fn() })
    const stop = inbox.start(registry)
    await vi.waitFor(() => expect(subscribed).toBe(true))

    const pendingSnap = envContracts.normalizeKivioLinkHostSnapshot({
      environmentId: 'env-local',
      label: 'ZMGIDD',
      enabled: true,
      linked: true,
      tunnelConnected: true,
      requireConnectDeviceApproval: true,
      pendingDevices: [{ proofKeyThumbprint: 'tp-ipad', verificationCode: 'WXYZ-9876', label: 'iPad Air' }],
      approvedDevices: [],
    })
    emitHostChanged(pendingSnap)
    // Duplicate emission for the same thumbprint does not duplicate the notice
    emitHostChanged(pendingSnap)

    const notices = getNotices()
    expect(notices).toHaveLength(1)
    expect(notices[0]?.message).toContain('iPad Air')
    expect(notices[0]?.message).toContain('WXYZ-9876')
    notices[0]?.onAction?.()
    expect(window.location.hash).toBe('#chat/settings?tab=remote')
    expect(getNotices()).toHaveLength(0)
    stop()
  })

  it('fetches initial host snapshot on start with Chinese fallback before viewer mounts and resolves renamed device labels dynamically', async () => {
    vi.spyOn(envContracts, 'safeIsTauriRuntime').mockReturnValue(true)
    vi.spyOn(envContracts.hostKivioLinkApi, 'subscribeChanged').mockResolvedValue(() => {})
    vi.spyOn(envContracts.hostKivioLinkApi, 'snapshot').mockResolvedValue(
      envContracts.normalizeKivioLinkHostSnapshot({
        environmentId: 'env-local',
        label: 'ZMGIDD',
        enabled: true,
        linked: true,
        tunnelConnected: true,
        requireConnectDeviceApproval: true,
        pendingDevices: [{ proofKeyThumbprint: 'tp-initial', verificationCode: 'INIT-9999', label: 'MacBook' }],
        approvedDevices: [],
      }),
    )

    const { a, registry, inbox } = setup()
    // Clear viewer to verify Chinese fallback before viewer mounts
    const unview = inbox.view({ environmentId: 'a', zh: false, navigate: vi.fn() })
    unview()
    const stop = inbox.start(registry)
    await vi.waitFor(() => {
      const notices = getNotices()
      expect(notices.some(n => n.message.includes('INIT-9999') && n.message.includes('新设备'))).toBe(true)
    })

    // Rename device 'a' dynamically in registry snapshot without replacing session
    const baseSnapshot = registry.getSnapshot()
    vi.spyOn(registry, 'getSnapshot').mockReturnValue({
      ...baseSnapshot,
      entries: baseSnapshot.entries.map(e =>
        e.target.environmentId === 'a'
          ? { ...e, target: { ...e.target, label: 'Renamed-A' } }
          : e,
      ),
    })
    inbox.view({ environmentId: 'b', zh: false, navigate: vi.fn() })
    a.items = [notice('renamed-alert')]
    a.changed()
    await vi.waitFor(() => {
      expect(showDeviceNotification).toHaveBeenCalledWith(
        'Kivio · Renamed-A',
        'Reply ready',
        expect.objectContaining({ environmentId: 'a', id: 'renamed-alert' }),
      )
    })
    stop()
  })
})
