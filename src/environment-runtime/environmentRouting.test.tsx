// @vitest-environment jsdom
import { openEnvironmentRoute } from './navigation'
import { invoke as invokeWindow, invokeEntity as invoke, listen, subscribeChatChannel } from '../api/environmentIpc'
import { open, save } from '../api/environmentDialog'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { dockApi } from '../chat/dock/api'
import { cacheKey, readCache, resetPullRequestCache, writeCache } from '../chat/dock/pullRequestCache'
import { sideAskSessionKeyFor, getOrCreateSideAskSession, updateSideAskSession, resetSideAskSessionsForTest } from '../chat/dock/sideAskStore'
import { chatApi, chatApiFor } from '../chat/api'
import { installRemoteTauriBridge } from '../api/remoteBridge'
import { environmentView, selectEnvironmentView } from '../api/environmentView'
import { createRegistrySessionSource, installDesktopMultiEnvironmentBridge, resolveSignedEnvironmentAssetUrl } from './activeEnvironmentBridge'
import { createMemoryCredentialVault } from './clientStore'
import { EnvironmentRegistry } from './registry'
import type { EnvironmentSupervisor } from './supervisor'

const cleanups: Array<() => void> = []
afterEach(() => {
  for (const cleanup of cleanups.splice(0).reverse()) cleanup()
  delete document.documentElement.dataset.remoteWeb
  selectEnvironmentView('', true)
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

function fixtureHosts(registry: EnvironmentRegistry, ids: string[]) {
  const snap = registry.getSnapshot()
  vi.spyOn(registry, 'getSnapshot').mockReturnValue({
    ...snap, defaultEnvironmentId: ids[0],
    entries: ids.map(id => ({ target: { kind: 'KivioLink', environmentId: id, label: id }, enabled: true, profile: null })),
  })
}

function setup(surface: 'desktop' | 'web' = 'desktop') {
  let aConnected = false
  const calls: Array<{ host: string; folder: unknown }> = []
  const requests: Array<{ host: string; cmd: string; commandId?: string }> = []
  const listeners = new Set<() => void>()
  const frames = new Map<string, (frame: Record<string, unknown>) => void>()
  const noop = () => undefined
  let callbackId = 0
  let eventId = 100
  const native = vi.fn(async (cmd: string) => cmd === 'plugin:event|listen' ? ++eventId : undefined)
  vi.stubGlobal('__TAURI_EVENT_PLUGIN_INTERNALS__', { unregisterListener: noop })
  vi.stubGlobal('__TAURI_INTERNALS__', Object.freeze({
    invoke: native,
    transformCallback: () => ++callbackId,
    unregisterCallback: noop,
    convertFileSrc: noop,
  }))
  function mockSession(host: string) {
    return {
      prepared: { descriptor: { environmentId: host }, httpBaseUrl: 'https://mock.invalid/' + host },
      invokeRpc: async (cmd: string, args: Record<string, unknown>, options?: { commandId?: string }) => {
        requests.push({ host, cmd, commandId: options?.commandId })
        if (cmd === 'chat_create_conversation') {
          calls.push({ host, folder: args.folder })
          return { success: true, conversation: { id: 'conv-' + host } }
        }
        return { settings: {}, version: { epoch: host, revision: 1 } }
      },
      sendFrame: noop,
      subscribeFrames: (receive: (frame: Record<string, unknown>) => void) => {
        frames.set(host, receive)
        return () => frames.delete(host)
      },
    }
  }
  function mockSupervisor(host: string) {
    const session = mockSession(host)
    return {
      getSession: () => host === 'B' || aConnected ? session : null,
      subscribeSession: (f: () => void) => {
        listeners.add(f)
        return () => listeners.delete(f)
      },
      subscribeState: () => noop,
      getState: () => ({ phase: host === 'B' || aConnected ? 'connected' : 'connecting' }),
    } as unknown as EnvironmentSupervisor
  }
  const registry = new EnvironmentRegistry({ vault: createMemoryCredentialVault() })
  const a = mockSupervisor('A')
  const b = mockSupervisor('B')
  vi.spyOn(registry, 'getSupervisor').mockImplementation(id => id === 'B' ? b : a)
  fixtureHosts(registry, ['A', 'B'])
  openEnvironmentRoute(registry, 'A', '#chat/shared')
  cleanups.push(surface === 'desktop'
    ? installDesktopMultiEnvironmentBridge(registry)
    : installRemoteTauriBridge({
        sessionSource: createRegistrySessionSource(registry),
        onStatusChange: noop,
        onRevoked: noop,
      }))
  return {
    frames,
    native,
    calls,
    requests,
    registry,
    disconnectA() {
      aConnected = false
      for (const notify of [...listeners]) notify()
    },
    connectA() {
      aConnected = true
      for (const notify of [...listeners]) notify()
    },
  }
}

describe.each(['desktop', 'web'] as const)('%s multi-environment bridge', (surface) => {
  it('routes Git status and badge snapshots to the same project host even for identical directories', async () => {
    const { requests, registry, connectA } = setup(surface)
    connectA()
    for (const host of ['A', 'B', 'A']) {
      openEnvironmentRoute(registry, host, '#chat/shared')
      const start = requests.length
      await dockApi.gitStatus('/work/repo')
      await dockApi.gitSnapshot('/work/repo', true)
      expect(requests.slice(start).filter(r => r.cmd.startsWith('dock_git_'))).toEqual([
        { host, cmd: 'dock_git_status' }, { host, cmd: 'dock_git_snapshot' },
      ])
    }
  })

  it('keeps live terminal and preview frames out of receipts and identifies writes on the remote host', async () => {
    const { requests, registry, connectA } = setup(surface)
    connectA()
    openEnvironmentRoute(registry, 'B', '#chat/shared')
    const read = ['dock_capabilities', 'dock_terminal_read', 'dock_terminal_resize', 'dock_terminal_write',
      'dock_project_preview', 'dock_project_repositories', 'dock_git_publish_readiness']
    const write = ['dock_fs_write', 'dock_git_commit', 'dock_pr_create', 'dock_pr_watch', 'dock_terminal_create', 'dock_terminal_close']
    for (const cmd of [...read, ...write]) await invoke(cmd, { workdir: '/work/repo' })
    const sent = requests.filter(r => r.cmd.startsWith('dock_'))
    expect(sent.map(r => r.host)).toEqual(Array(sent.length).fill('B'))
    expect(sent.filter(r => !r.commandId).map(r => r.cmd)).toEqual(read)
    expect(sent.filter(r => r.commandId).map(r => r.cmd)).toEqual(write)
    expect(new Set(sent.filter(r => r.commandId).map(r => r.commandId)).size).toBe(write.length)
  })

  it('isolates PR persistence and side questions including drafts across hosts and projects', () => {
    const { registry, connectA } = setup(surface)
    connectA()
    openEnvironmentRoute(registry, 'A', '#chat/shared')
    const key = () => cacheKey('/work/repo', 'open')
    writeCache(key(), {
      status: 'ready', items: [], repository: 'A-only', repositoryUrl: '', hint: '', viewer: '',
      defaultBranch: 'main', currentBranch: 'main', current: null, totalCount: 0, endCursor: null, hasMore: false,
    })
    resetPullRequestCache({ keepStorage: true })
    for (const id of ['shared', null]) updateSideAskSession(sideAskSessionKeyFor(id, 'P'), s => ({ ...s, draft: 'A-only' }))
    expect(getOrCreateSideAskSession(sideAskSessionKeyFor(null, 'Q')).draft).toBe('')
    openEnvironmentRoute(registry, 'B', '#chat/shared')
    expect(readCache(key())).toBeUndefined()
    for (const id of ['shared', null]) expect(getOrCreateSideAskSession(sideAskSessionKeyFor(id, 'P')).draft).toBe('')
    openEnvironmentRoute(registry, 'A', '#chat/shared')
    expect(readCache(key())?.data.repository).toBe('A-only')
    expect(getOrCreateSideAskSession(sideAskSessionKeyFor('shared')).draft).toBe('A-only')
    resetPullRequestCache()
    resetSideAskSessionsForTest()
  })

  it('refreshes both lists on same-host reconnect and releases stopped listeners', async () => {
    const { connectA, disconnectA } = setup(surface)
    connectA()
    const bots = vi.fn()
    const chats = vi.fn()
    const stopBots = await listen('bots-changed', bots)
    const stopChats = await listen('chat-conversations-changed', chats)
    disconnectA()
    connectA()
    expect.soft(bots).toHaveBeenCalledTimes(1)
    expect.soft(chats).toHaveBeenCalledTimes(1)
    if (surface === 'desktop') expect(bots.mock.calls[0]?.[0].id).toBeLessThan(0)
    await stopBots()
    await stopChats()
    bots.mockClear()
    chats.mockClear()
    disconnectA()
    connectA()
    expect(bots).not.toHaveBeenCalled()
    expect(chats).not.toHaveBeenCalled()
  })

  it('reconnects to the original host and submits exactly once', async () => {
    const { calls, connectA } = setup(surface)
    const pending = chatApi.createConversation(undefined, undefined, 'draft-for-A')
    expect(calls).toHaveLength(0)
    connectA()
    expect((await pending).id).toBe('conv-A')
    expect(calls).toEqual([{ host: 'A', folder: 'draft-for-A' }])
  })

  it('never redirects a waiting write to a newly selected host', async () => {
    const { calls, registry, connectA } = setup(surface)
    const pending = chatApi.createConversation(undefined, undefined, 'draft-for-A')
    expect(calls).toHaveLength(0)
    openEnvironmentRoute(registry, 'B', '#chat/shared')
    expect.soft(calls.filter(c => c.host === 'B')).toEqual([])
    openEnvironmentRoute(registry, 'A', '#chat/shared')
    connectA()
    await expect(pending).rejects.toMatchObject({ name: 'AbortError' })
    expect(calls).toEqual([])
  })

  it('rejects commands from a retired editor even after returning to the same entity ID', async () => {
    const { calls, connectA, registry } = setup(surface)
    connectA()
    const original = chatApiFor(environmentView())
    openEnvironmentRoute(registry, 'B', '#chat/shared')
    await expect(original.createConversation()).rejects.toMatchObject({ name: 'AbortError' })
    const created = await chatApiFor(environmentView()).createConversation()
    expect(created.environmentId).toBe('B')
    openEnvironmentRoute(registry, 'A', '#chat/shared')
    await expect(original.createConversation()).rejects.toMatchObject({ name: 'AbortError' })
    expect(calls.map(call => call.host)).toEqual(['B'])
  })

  it('uses the newly opened entity owner for a new write', async () => {
    const { calls, registry } = setup(surface)
    openEnvironmentRoute(registry, 'B', '#chat/shared')
    const result = await chatApi.createConversation(undefined, undefined, 'draft-for-B')
    expect(result.id).toBe('conv-B')
    expect(calls).toEqual([{ host: 'B', folder: 'draft-for-B' }])
  })

  it('cancels before dispatch if the route becomes ready just before switching', async () => {
    const { requests, registry, connectA } = setup(surface)
    const writes = [
      'chat_send_message', 'chat_save_pasted_attachment', 'chat_confirm_tool_call',
      'chat_cancel_stream', 'bots_update', 'scheduled_task_save', 'scheduled_task_run_now',
    ]
    const pending = writes.map(cmd => invoke(cmd, { id: 'shared-id' }))
    connectA()
    openEnvironmentRoute(registry, 'B', '#chat/shared')
    for (const promise of pending) await expect(promise).rejects.toMatchObject({ name: 'AbortError' })
    expect(requests.filter(({ cmd }) => writes.includes(cmd))).toEqual([])
  })

  it('discards late data even if the user has already returned to A', async () => {
    const { calls, registry, connectA } = setup(surface)
    connectA()
    const pending = chatApi.createConversation(undefined, undefined, 'before-switch')
    expect(calls).toEqual([{ host: 'A', folder: 'before-switch' }])
    openEnvironmentRoute(registry, 'B', '#chat/shared')
    openEnvironmentRoute(registry, 'A', '#chat/shared')
    await expect(pending).rejects.toMatchObject({ name: 'AbortError' })
    expect(calls).toHaveLength(1)
  })

  it('keeps task and handoff reads out of admission while identifying each write', async () => {
    const { requests, connectA } = setup(surface)
    connectA()
    const reads = ['scheduled_tasks_snapshot', 'scheduled_task_runs', 'scheduled_tasks_runs_dashboard',
      'scheduled_task_preview', 'scheduled_task_webhook_status']
    for (const cmd of reads) await invoke(cmd)
    for (const action of ['options', 'start', 'cancel', 'adopt']) {
      await invoke('kivio_peer_handoff', { action: { action, threadId: 'source' } })
    }
    await invoke('scheduled_task_run_now', { id: 'task' })
    const ids = requests.filter(({ cmd }) => reads.includes(cmd) ||
      cmd === 'scheduled_task_run_now' || cmd === 'kivio_peer_handoff').map(r => r.commandId)
    expect(ids.slice(0, 6)).toEqual(Array(6).fill(undefined))
    expect(ids.slice(6)).toEqual(Array(4).fill(expect.any(String)))
    expect(new Set(ids.slice(6)).size).toBe(4)
  })

  it('assigns one unique command ID per peer mutation and none to a listing', async () => {
    const { requests, connectA } = setup(surface)
    connectA()
    for (const action of ['list', 'invite', 'revoke']) {
      await invoke('kivio_peer_settings', { action: { action } })
    }
    const ids = requests.filter(item => item.cmd === 'kivio_peer_settings').map(item => item.commandId)
    expect(ids).toEqual([undefined, expect.any(String), expect.any(String)])
    expect(ids[1]).not.toEqual(ids[2])
  })
})

it('routes live frames with read-only Tauri globals and ignores late frames after switching hosts', async () => {
  const { connectA, registry, frames } = setup()
  connectA()
  const receiveA = frames.get('A')!
  const onMessage = vi.fn()
  const onReset = vi.fn()
  const stop = await listen('chat-protocol-channel-reset', onReset)
  await subscribeChatChannel('same-id', onMessage)
  const frame = { type: 'chat_protocol', event: { conversationId: 'same-id' } }
  receiveA({ type: 'chat_protocol', event: { conversationId: 'other' } })
  receiveA(frame)
  expect(onMessage).toHaveBeenCalledWith(frame.event)
  openEnvironmentRoute(registry, 'B', '#chat/shared')
  expect(onReset).toHaveBeenCalledOnce()
  receiveA(frame)
  frames.get('B')!(frame)
  expect(onMessage).toHaveBeenCalledOnce()
  await stop()
})

it('does not open native file pickers on behalf of a remote desktop view', async () => {
  const { connectA } = setup()
  connectA()
  expect(await open()).toBeNull()
  expect(await save()).toBeNull()
})

it('keeps native popout membership and window operations separate from a remote conversation', async () => {
  const { registry, connectA, requests, native } = setup()
  const snapshot = registry.getSnapshot()
  vi.spyOn(registry, 'getSnapshot').mockImplementation(() => ({ ...snapshot, primaryLocalEnvironmentId: 'A' }))
  connectA()
  openEnvironmentRoute(registry, 'B', '#chat/shared')
  const remote = chatApiFor(environmentView())
  await expect(remote.listConversationPopouts()).resolves.toEqual([])
  await expect(remote.focusConversationPopout('shared')).resolves.toBe(false)
  await expect(remote.openConversationPopout('shared')).rejects.toMatchObject({ name: 'NotSupportedError' })
  await remote.closeConversationPopout('shared')
  expect(requests.some(({ cmd }) => cmd.includes('popout'))).toBe(false)
  expect(native.mock.calls.some(([cmd]) => cmd.includes('popout'))).toBe(false)
  // Navigating to B reads its execution settings independently of these calls.
  const start = requests.length
  await invokeWindow('get_settings')
  await invoke('get_settings')
  expect(requests.slice(start).map(({ host, cmd }) => [host, cmd])).toEqual([['A', 'get_settings'], ['B', 'get_settings']])
})

it('pins local management to the primary daemon while browsing another machine', async () => {
  const { registry, connectA, requests } = setup()
  const snapshot = registry.getSnapshot()
  vi.spyOn(registry, 'getSnapshot').mockImplementation(() => ({ ...snapshot, primaryLocalEnvironmentId: 'A' }))
  openEnvironmentRoute(registry, 'B', '#chat/shared')
  await expect(invoke('remote_web_update_config')).rejects.toThrow('尚未连接')
  connectA()
  await invoke('remote_web_update_config')
  await invoke('kivio_link_approve_device')
  await invoke('host_resources_snapshot')
  expect(requests.filter(({ cmd }) => cmd === 'host_resources_snapshot'))
    .toEqual([{ host: 'A', cmd: 'host_resources_snapshot', commandId: undefined }])
  await invoke('kivio_primary_local_proof')
  await invoke('remote_web_copy_master_token')
  expect(requests.filter(({ cmd }) => cmd.startsWith('remote_web_') || cmd.startsWith('kivio_')))
    .toEqual([
      { host: 'A', cmd: 'remote_web_update_config', commandId: expect.any(String) },
      { host: 'A', cmd: 'kivio_link_approve_device', commandId: expect.any(String) },
    ])
})

describe('connection replacement within one environment', () => {
  function host() {
    const registry = new EnvironmentRegistry({ vault: createMemoryCredentialVault() })
    cleanups.push(() => registry.dispose())
    fixtureHosts(registry, ['same'])
    openEnvironmentRoute(registry, 'same', '#chat/shared')
    const session = (id: string) => ({
      prepared: { environmentId: id, descriptor: { environmentId: 'same' }, httpBaseUrl: 'https://test.invalid/relay/same' },
      invokeRpc: vi.fn(async () => ({ relativeUrl: '/asset?proof=current', expiresAt: Date.now() + 1_800_000 })),
    })
    const first = session('same')
    const next = session('same')
    const release = vi.fn()
    const subscribe = vi.fn(() => () => {})
    const oldSupervisor = { getSession: () => first, subscribeSession: () => release, subscribeState: () => () => {} }
    const newSupervisor = { getSession: () => next, subscribeSession: subscribe, subscribeState: () => () => {} }
    const get = vi.spyOn(registry, 'getSupervisor').mockReturnValue(oldSupervisor as unknown as EnvironmentSupervisor)
    return {
      registry, first, next, release, subscribe,
      replace: () => get.mockReturnValue(newSupervisor as unknown as EnvironmentSupervisor),
    }
  }

  it('rebinds listeners when removing and recreating the same environment', async () => {
    const { registry, replace, release, subscribe } = host()
    const source = createRegistrySessionSource(registry)
    const onChange = vi.fn()
    cleanups.push(source.subscribeEditorSession(onChange))
    replace()
    await registry.setLoadBalancingWeight('same', 2)
    expect(release).toHaveBeenCalledOnce()
    expect(subscribe).toHaveBeenCalledOnce()
    expect(onChange).toHaveBeenCalledOnce()
  })

  it('does not share cached or pending signed assets across connections', async () => {
    const { registry, first, next, replace } = host()
    const sign = () => resolveSignedEnvironmentAssetUrl('file', { registry })
    const old = sign()
    replace()
    const current = sign()
    expect.soft(await old).toBeNull()
    expect(await current).toBe('https://test.invalid/relay/same/asset?proof=current')
    await sign()
    expect(first.invokeRpc).toHaveBeenCalledOnce()
    expect(next.invokeRpc).toHaveBeenCalledOnce()
  })

  it('rejects a mismatched prepared identity even if the descriptor matches', async () => {
    const { registry, first } = host()
    first.prepared.environmentId = 'unexpected'
    const source = createRegistrySessionSource(registry)
    expect(source.getEditorSession()).toBeNull()
    await expect(source.waitForEditorSession(new AbortController().signal)).rejects.toThrow('设备身份')
    expect(await resolveSignedEnvironmentAssetUrl('file', { registry })).toBeNull()
    expect(first.invokeRpc).not.toHaveBeenCalled()
  })
})
