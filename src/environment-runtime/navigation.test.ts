// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import { bindEmbeddedHost } from './embeddedHost'
import { editorOwner, installEnvironmentNavigation, openEnvironmentRoute } from './navigation'
import { getSharedEnvironmentRegistry, type EnvironmentRegistry } from './registry'
import { botCommands, createBotOnEnvironment, invokeOnEnvironment, showDeviceNotification, transferBaseUrl } from './targetedCommand'

vi.mock('./registry', () => ({ getSharedEnvironmentRegistry: vi.fn() }))

const a = 'local + 1'
const b = 'peer&2'
let dispose: (() => void) | undefined

function setup(path: string, ids = [a, b], desktop = false) {
  history.replaceState(null, '', path)
  const listeners = new Set<() => void>()
  const entries = ids.map(environmentId => ({ enabled: true, target: { environmentId } }))
  const registry = {
    getSnapshot: () => ({ entries, defaultEnvironmentId: a, primaryLocalEnvironmentId: desktop ? a : null }),
    subscribe: (listener: () => void) => {
      listeners.add(listener)
      return () => listeners.delete(listener)
    },
    isEmbeddedPrimaryLocal: (id: string) => desktop && id === a,
    getSupervisor: vi.fn(),
  } as unknown as EnvironmentRegistry
  vi.mocked(getSharedEnvironmentRegistry).mockReturnValue(registry)
  dispose = installEnvironmentNavigation(registry)
  return registry
}

afterEach(() => {
  dispose?.()
  history.replaceState(null, '', '/')
  vi.resetAllMocks()
})

const scope = () => new URL(location.href).searchParams.get('env')

describe('environment-scoped navigation', () => {
  it('always delivers desktop notifications to local IPC and never to the remote conversation host', async () => {
    const registry = setup('/?env=peer%262#chat/shared', [a, b], true)
    const native = vi.fn(async () => true)
    const release = bindEmbeddedHost(registry, native)
    const target = { environmentId: b, conversationId: 'shared', id: 'notice' }
    await expect(showDeviceNotification('Remote', 'Complete', target)).resolves.toBe(true)
    expect(native).toHaveBeenCalledWith('show_device_notification', { title: 'Remote', body: 'Complete', target })
    await expect(invokeOnEnvironment(b, 'show_device_notification')).rejects.toThrow('Unsupported')
    release()
    setup('/?env=peer%262#chat/shared', [b], false)
    await expect(showDeviceNotification('Remote', 'Complete', target)).resolves.toBe(false)
  })

  it('opens a project without changing the catalog, notifying its listeners or replacing the window host', () => {
    const registry = setup('/?env=peer%262#chat/shared', [a, b], true)
    const listener = vi.fn()
    registry.subscribe(listener)
    expect(editorOwner(registry)).toBe(b)
    openEnvironmentRoute(registry, a, '#chat?project=alpha')
    expect([scope(), location.hash, editorOwner(registry)]).toEqual([a, '#chat?project=alpha', a])
    openEnvironmentRoute(registry, b, '#chat?project=alpha')
    expect([scope(), location.hash, editorOwner(registry)]).toEqual([b, '#chat?project=alpha', b])
    expect(registry.getSnapshot().defaultEnvironmentId).toBe(a)
    expect(listener).not.toHaveBeenCalled()
  })

  it('goes back and forward across devices even when entity ids match', async () => {
    const registry = setup('/?env=local+%2B+1#chat/shared')
    openEnvironmentRoute(registry, b, '#chat/shared')
    expect(scope()).toBe(b)
    history.back()
    await vi.waitFor(() => expect(editorOwner(registry)).toBe(a))
    history.forward()
    await vi.waitFor(() => expect(editorOwner(registry)).toBe(b))
    expect(location.hash).toBe('#chat/shared')
  })

  it.each(['/?env=removed#chat/secret', '/#chat/secret', '/#chat?project=secret'])(
    'drops the entity from an unresolvable shared URL %s', (path) => {
      const registry = setup(path)
      expect([scope(), location.hash]).toEqual([a, '#chat'])
      expect(() => openEnvironmentRoute(registry, 'removed', '#chat/shared')).toThrow()
    },
  )

  it.each([true, false])('keeps legacy links with a known owner (desktop %s)', desktop => {
    setup('/#chat/old', desktop ? [a, b] : [a], desktop)
    expect([scope(), location.hash]).toEqual([a, '#chat/old'])
  })

  it('still fires hashchange for same-owner navigation when ?env is absent', async () => {
    const registry = setup('/?env=local+%2B+1#chat/first', [a, b], true)
    // Strip ?env without changing editorOwner so same-owner navigation must reconcile the URL and still fire hashchange.
    history.replaceState(null, '', '/#chat/first')
    const onHashChange = vi.fn()
    window.addEventListener('hashchange', onHashChange)
    try {
      openEnvironmentRoute(registry, a, '#chat/second')
      expect([scope(), location.hash, editorOwner(registry)]).toEqual([a, '#chat/second', a])
      await vi.waitFor(() => expect(onHashChange).toHaveBeenCalledTimes(1))
    } finally {
      window.removeEventListener('hashchange', onHashChange)
    }
  })
})

describe('targeted workbench requests', () => {
  it('routes only managed catalog operations to the chosen device with stable write receipts', async () => {
    const registry = setup('/#chat')
    const invokeRpc = vi.fn().mockResolvedValue(null)
    const session = { prepared: { environmentId: b }, invokeRpc }
    vi.mocked(registry.getSupervisor).mockReturnValue({
      getSession: () => session,
    } as unknown as ReturnType<EnvironmentRegistry['getSupervisor']>)
    await invokeOnEnvironment(b, 'market_snapshot')
    await invokeOnEnvironment(b, 'market_install', { id: 'example' }, 'retry-id')
    await invokeOnEnvironment(b, 'market_refresh')
    await invokeOnEnvironment(b, 'market_set_enabled', { id: 'example', enabled: false })
    await invokeOnEnvironment(b, 'market_uninstall', { id: 'example' })
    expect(invokeRpc.mock.calls.map(call => call[2].commandId)).toEqual([
      undefined, 'retry-id', expect.any(String), expect.any(String), expect.any(String),
    ])
    await expect(invokeOnEnvironment(a, 'market_install', { id: 'example' })).rejects.toThrow()
    await expect(invokeOnEnvironment(b, 'plugin_packages_import')).rejects.toThrow()
    expect(invokeRpc).toHaveBeenCalledTimes(5)
  })

  it('introduces only the matching direct host and sends push changes to that owner', async () => {
    const registry = setup('/#chat')
    const invokeRpc = vi.fn().mockResolvedValue(null)
    const prepared = {
      environmentId: b, target: { environmentId: b, kind: 'Direct' }, httpBaseUrl: 'https://desktop.local:4000/',
    }
    const session = { prepared, invokeRpc }
    vi.mocked(registry.getSupervisor).mockReturnValue({
      getSession: () => session,
    } as unknown as ReturnType<EnvironmentRegistry['getSupervisor']>)
    expect(transferBaseUrl(b)).toBe('https://desktop.local:4000')
    expect(transferBaseUrl(a)).toBeNull()
    await invokeOnEnvironment(b, 'device_push_key')
    await invokeOnEnvironment(b, 'device_push_subscribe', { subscription: {} })
    await invokeOnEnvironment(b, 'device_push_unsubscribe', { endpoint: 'retired' })
    expect(invokeRpc.mock.calls.map(call => call[2].commandId)).toEqual([undefined, expect.any(String), expect.any(String)])
    expect(invokeRpc.mock.calls[1][2].commandId).not.toBe(invokeRpc.mock.calls[2][2].commandId)
    for (const base of ['https://wrong@host/', 'https://host/t/path', 'http://host/?key=secret', 'https://host/#secret']) {
      prepared.httpBaseUrl = base
      expect(transferBaseUrl(b)).toBeNull()
    }
    prepared.httpBaseUrl = 'http://localhost:3773'
    prepared.target.kind = 'Ssh'
    expect(transferBaseUrl(b)).toBeNull()
    prepared.target = { environmentId: a, kind: 'Direct' }
    expect(transferBaseUrl(b)).toBeNull()
    await expect(invokeOnEnvironment(b, 'device_push_subscribe')).rejects.toThrow()
    expect(invokeRpc).toHaveBeenCalledTimes(3)
  })

  it('uses captured native IPC even when viewing a peer and rejects unsupported writes', async () => {
    const registry = setup('/?env=peer%262#chat', [a, b], true)
    const native = vi.fn().mockResolvedValue('local')
    const release = bindEmbeddedHost(registry, native)
    await expect(invokeOnEnvironment(a, 'bots_get_snapshot')).resolves.toBe('local')
    await expect(invokeOnEnvironment(a, 'chat_send_message')).rejects.toThrow()
    expect(native).toHaveBeenCalledTimes(1)
    expect(editorOwner(registry)).toBe(b)
    release()
    await expect(invokeOnEnvironment(a, 'bots_get_snapshot')).rejects.toThrow()
  })

  it('routes identical bot IDs to their owners independently of the editor', async () => {
    const registry = setup('/?env=peer%262#chat/shared', [a, b], true)
    const native = vi.fn().mockResolvedValue({ conversation: { id: 'topic' } })
    const release = bindEmbeddedHost(registry, native)
    const invokeRpc = vi.fn().mockResolvedValue({ success: true })
    const session = { prepared: { environmentId: b }, invokeRpc }
    vi.mocked(registry.getSupervisor).mockReturnValue({
      getSession: () => session,
    } as unknown as ReturnType<EnvironmentRegistry['getSupervisor']>)
    try {
      const remoteBot = botCommands(b, 'shared')
      await botCommands(a, 'shared').createTopic()
      expect(native).toHaveBeenCalledWith('bots_create_topic_chat', { botId: 'shared' })
      expect(editorOwner(registry)).toBe(b)
      openEnvironmentRoute(registry, a, '#chat/shared')
      await remoteBot.update({ paused: true })
      expect(invokeRpc).toHaveBeenCalledWith('bots_update', { botId: 'shared', patch: { paused: true } },
        { commandId: expect.any(String) })
      expect(editorOwner(registry)).toBe(a)
      await createBotOnEnvironment(b, { name: 'Assistant' })
      expect(invokeRpc).toHaveBeenLastCalledWith('bots_create', { input: { name: 'Assistant' } }, { commandId: expect.any(String) })
      expect(editorOwner(registry)).toBe(a)
      session.prepared.environmentId = a
      await expect(createBotOnEnvironment(b, { name: 'Assistant' })).rejects.toThrow()
      await expect(remoteBot.remove()).rejects.toThrow()
      expect(invokeRpc).toHaveBeenCalledTimes(2)
      expect(native).toHaveBeenCalledTimes(1)
    } finally {
      release()
    }
  })

  it('rejects a mismatched identity and a result from a retired connection', async () => {
    const registry = setup('/#chat')
    const invokeRpc = vi.fn().mockResolvedValue('result')
    const session = { prepared: { environmentId: b, descriptor: { environmentId: a } }, invokeRpc }
    let connected = true
    vi.mocked(registry.getSupervisor).mockReturnValue({
      getSession: () => connected ? session : null,
    } as unknown as ReturnType<EnvironmentRegistry['getSupervisor']>)
    await expect(invokeOnEnvironment(b, 'bots_get_snapshot')).rejects.toThrow()
    expect(invokeRpc).not.toHaveBeenCalled()
    session.prepared.descriptor.environmentId = b
    const result = invokeOnEnvironment(b, 'bots_get_snapshot')
    connected = false
    await expect(result).rejects.toMatchObject({ name: 'AbortError' })
    expect(editorOwner(registry)).toBe(a)
  })
})
