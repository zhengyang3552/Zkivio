import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
  botCommands, buildCrossMachineProjectGroups, getSharedEnvironmentRegistry, invokeOnEnvironment, normalizeShellSnapshot,
  type EnvironmentRegistry, type ShellSnapshot,
} from '../environment-runtime/public/index'
import { DeviceWorkbench } from './DeviceWorkbench'
import { createDeviceInbox, DeviceInboxContext } from './deviceNotifications'

vi.mock('../environment-runtime/public/index', async importOriginal => ({
  ...await importOriginal<typeof import('../environment-runtime/public/index')>(),
  botCommands: vi.fn(),
  getSharedEnvironmentRegistry: vi.fn(),
  invokeOnEnvironment: vi.fn(),
}))

const request = { conversationId: 'topic', runId: 'run', interactionId: 'tool', kind: 'approval' }

function catalog(sameNames = false) {
  let notify = () => {}
  let update = () => {}
  let remote: ShellSnapshot = normalizeShellSnapshot({
    projects: [{ id: 'repo', name: 'Mac project', root_path: '/private/work/web' }],
    bots: [{ id: 'bot', name: 'Editor', homeConversationId: 'topic', needsYouCount: 1, avatar: '🌿' },
      ...(sameNames ? [{ id: 'bot2', name: 'Editor', homeConversationId: 'other' }] : [])],
    threads: [{ id: 'topic', title: 'Shared' }],
  })
  const controller = {
    subscribe: (listener: () => void) => { update = listener; return () => { update = () => {} } },
    getState: () => ({ snapshot: remote, status: connected ? 'live' : 'cached' }),
    getSnapshotTime: () => 1712345678000,
  }
  let connected = true
  let paired = true
  let blocked = false
  const mac = { target: { label: 'Mac', environmentId: 'mac' }, enabled: true }
  const primary = { target: { label: sameNames ? 'Mac' : 'PC', environmentId: 'pc' }, enabled: true }
  const session = {}
  const registry = {
    subscribe: (listener: () => void) => { notify = listener; return () => { notify = () => {} } },
    getSnapshot: () => ({ entries: paired ? [primary, mac] : [primary], states: { mac: { phase: blocked ? 'blocked' : 'connected' } } }),
    getShellController: (id: string) => id === 'mac' && paired ? controller : undefined,
    getSupervisor: (id: string) => id === 'mac' ? { getSession: () => connected ? session : null } : undefined,
    isEmbeddedPrimaryLocal: (id: string) => id === 'pc',
  }
  vi.mocked(getSharedEnvironmentRegistry).mockReturnValue(registry as unknown as EnvironmentRegistry)
  return {
    offline() { connected = false; notify() },
    remove() { paired = false; notify() },
    block() { blocked = true; notify() },
    rename() {
      remote = { ...remote, threads: [{ ...remote.threads[0]!, title: 'Renamed' }] }
      update()
    },
  }
}

let pending: typeof request[]
async function read(id: string, cmd: string) {
  switch (cmd) {
    case 'device_pending_interactions':
      return id === 'mac' ? pending : []
    case 'scheduled_tasks_snapshot':
      return { tasks: [{ id: 'job', enabled: true, name: 'Daily' }], liveRuns: [{ taskId: 'job', status: 'running' }] }
    case 'chat_get_conversations': return { conversations: [{ id: 'topic', title: 'Shared' }] }
    case 'chat_get_projects': return { projects: [{ id: 'repo', name: 'PC project', root_path: 'C:\\repo\\web' }] }
    case 'bots_get_snapshot': return { bots: [{ id: 'bot', name: 'Editor', homeConversationId: 'topic' }] }
    default: throw new Error('Unexpected command')
  }
}

function open() {
  const onNavigate = vi.fn()
  render(<DeviceWorkbench lang="en" onNavigate={onNavigate} onClose={vi.fn()} />)
  return onNavigate
}

const button = (name: RegExp) => screen.getByRole('button', { name })

describe('Device workbench', () => {
  beforeEach(() => {
    HTMLDialogElement.prototype.showModal ??= function () { this.open = true }
    pending = [request, request]
    vi.mocked(invokeOnEnvironment).mockImplementation(read as typeof invokeOnEnvironment)
  })
  afterEach(() => { cleanup(); vi.resetAllMocks() })

  it('opens the right host from a notification, folds duplicate pending rows and only marks matching results', async () => {
    catalog()
    const center = createDeviceInbox()
    const notice = { id: 'event', conversationId: 'topic', createdAt: Date.now(), read: false }
    const pc = { items: [{ ...notice, kind: 'completed' as const }], unread: 1, notificationsEnabled: false }
    const mac = { items: [{ ...notice, kind: 'approval' as const }], unread: 1, notificationsEnabled: false }
    const feeds = new Map<string, typeof pc | typeof mac>([['pc', pc], ['mac', mac]])
    const snapshot = { feeds, unread: 2 }
    vi.spyOn(center, 'snapshot').mockReturnValue(snapshot)
    const mark = vi.spyOn(center, 'mark').mockResolvedValue()
    const navigate = vi.fn()
    render(<DeviceInboxContext.Provider value={center}>
      <DeviceWorkbench lang="en" initialInbox onNavigate={navigate} onClose={vi.fn()} />
    </DeviceInboxContext.Provider>)
    const approval = await screen.findByRole('button', { name: /Shared.*Approval needed/ })
    expect(screen.queryByText('Tool approval')).toBeNull()
    fireEvent.click(approval)
    expect(navigate).toHaveBeenCalledWith({ kind: 'conversation', environmentId: 'mac', id: 'topic' })
    expect(mark).not.toHaveBeenCalled()
    fireEvent.change(screen.getByLabelText('Search devices and items'), { target: { value: 'Reply ready' } })
    fireEvent.click(button(/^Mark as read$/))
    await waitFor(() => expect(mark).toHaveBeenCalledTimes(1))
    expect(mark).toHaveBeenCalledWith('pc', ['event'])
  })

  it('routes colliding IDs to their own host, keeps projects independent and subscribes to background changes', async () => {
    const host = catalog()
    const openTarget = open()
    await screen.findByText('PC project')
    expect(screen.queryByText(/Repo ·/)).toBeNull()
    fireEvent.click(button(/Editor PC/))
    fireEvent.click(button(/Editor Mac/))
    fireEvent.click(button(/^Mac project/))
    expect(openTarget.mock.calls.map(([target]) => target)).toEqual([
      { kind: 'bot', environmentId: 'pc', id: 'bot', homeConversationId: 'topic' },
      { kind: 'bot', environmentId: 'mac', id: 'bot', homeConversationId: 'topic' },
      { kind: 'project', environmentId: 'mac', id: 'repo' },
    ])
    act(host.rename)
    fireEvent.click(button(/Renamed Mac/))
    expect(openTarget).toHaveBeenLastCalledWith({ kind: 'conversation', environmentId: 'mac', id: 'topic' })
    fireEvent.click(button(/^Tasks$/))
    fireEvent.click(button(/Daily Running PC/))
    expect(openTarget).toHaveBeenLastCalledWith({ kind: 'schedule', environmentId: 'pc', id: 'job' })
    expect(vi.mocked(invokeOnEnvironment).mock.calls.filter(([, cmd]) => cmd === 'device_project_identities')).toHaveLength(0)
  })

  it('opens a missing home only on its owner, and ignores a late response after another selection', async () => {
    catalog()
    vi.mocked(invokeOnEnvironment).mockImplementation(((id: string, cmd: string) =>
      cmd === 'bots_get_snapshot' ? Promise.resolve({ bots: [{ id: 'bot', name: 'New' }] }) : read(id, cmd)) as typeof invokeOnEnvironment)
    let resolve!: (value: { conversation: { id: string } }) => void
    const openHome = vi.fn(() => new Promise<{ conversation: { id: string } }>(done => { resolve = done }))
    vi.mocked(botCommands).mockReturnValue({ openHome, createTopic: vi.fn(), remove: vi.fn(), update: vi.fn() })
    const navigate = open()
    const home = await screen.findByRole('button', { name: /New PC/ })
    fireEvent.click(home)
    fireEvent.click(home)
    expect(openHome).toHaveBeenCalledTimes(1)
    expect(botCommands).toHaveBeenCalledWith('pc', 'bot')
    fireEvent.click(button(/Editor Mac/))
    await act(async () => resolve({ conversation: { id: 'late' } }))
    expect(navigate).toHaveBeenCalledTimes(1)
    expect(navigate).toHaveBeenCalledWith({ kind: 'bot', environmentId: 'mac', id: 'bot', homeConversationId: 'topic' })
  })

  it('keeps the whole collaboration draft while browsing the directory and inbox', async () => {
    catalog()
    render(<DeviceWorkbench lang="en" initialBot={{ environmentId: 'pc', id: 'bot', homeConversationId: 'topic' }}
      onNavigate={vi.fn()} onClose={vi.fn()} />)
    const field = await screen.findByLabelText('Message')
    fireEvent.change(field, { target: { value: 'unfinished' } })
    fireEvent.click(button(/^Delegate task$/))
    fireEvent.click(screen.getByLabelText('Automatically return replies'))
    fireEvent.click(button(/^Directory$/))
    expect(screen.queryByRole('textbox', { name: 'Message' })).toBeNull()
    fireEvent.click(button(/^Inbox/))
    fireEvent.click(button(/^Collaborate$/))
    expect(screen.getByLabelText('Message')).toHaveValue('unfinished')
    expect(button(/^Source Bot$/)).toHaveTextContent('PC')
    expect(button(/^Destination Bot$/)).toHaveTextContent('Mac')
    expect(button(/^Delegate task$/)).toHaveAttribute('aria-pressed', 'true')
    expect(screen.getByText('Review before returning')).toBeTruthy()
  })

  it('searches all connected devices without a device selector', async () => {
    catalog()
    const onNavigate = open()
    await screen.findByText('PC project')
    expect(screen.getByText('🌿')).toBeTruthy()
    expect(screen.queryByRole('button', { name: /Mac Online|All devices/ })).toBeNull()
    expect(screen.getByText('Mac project')).toBeTruthy()
    const input = screen.getByLabelText('Search devices and items')
    fireEvent.change(input, { target: { value: 'PC project' } })
    expect(screen.getByText('PC project')).toBeTruthy()
    expect(screen.queryByText('Mac project')).toBeNull()
    fireEvent.change(input, { target: { value: '' } })
    expect(screen.getByText('Mac project')).toBeTruthy()
    expect(onNavigate).not.toHaveBeenCalled()
  })

  it('shows timing without disclosing file watcher paths or task instructions', async () => {
    catalog()
    vi.mocked(invokeOnEnvironment).mockImplementation(((id: string, cmd: string) =>
      cmd === 'scheduled_tasks_snapshot' && id === 'mac'
        ? Promise.resolve({ tasks: [
          { id: '1', name: 'Report', enabled: true, schedule: { kind: 'daily', hour: 9, minute: 5 }, prompt: 'private instructions' },
          { id: '2', name: 'Watch', enabled: false, schedule: { kind: 'fileWatch', path: '/private/input' } },
        ], liveRuns: [] })
        : read(id, cmd)) as typeof invokeOnEnvironment)
    open()
    fireEvent.click(button(/^Tasks$/))
    await screen.findByText(/09:05/)
    expect(screen.queryByText(/private/)).toBeNull()
    expect(button(/Watch .*Paused Mac/)).toBeTruthy()
  })

  it('deduplicates pending items and returns to the original conversation, without answering stale approvals', async () => {
    catalog()
    const onNavigate = open()
    fireEvent.click(await screen.findByRole('button', { name: /Inbox · 2/ }))
    fireEvent.click(button(/Shared Tool approval Mac/))
    expect(onNavigate).toHaveBeenCalledWith({ kind: 'conversation', environmentId: 'mac', id: 'topic' })
    expect(screen.getAllByText('Tool approval')).toHaveLength(1)
    pending = []
    fireEvent.click(button(/Refresh/))
    await waitFor(() => expect(screen.queryByText('Tool approval')).toBeNull())
    fireEvent.click(screen.getByText('Needs you · 1'))
    expect(onNavigate).toHaveBeenLastCalledWith({
      kind: 'bot', environmentId: 'mac', id: 'bot', homeConversationId: 'topic', botPanel: 'bot_items',
    })
  })

  it('keeps the native unread flag scoped to its device', async () => {
    catalog()
    vi.mocked(invokeOnEnvironment).mockImplementation(((id: string, cmd: string) =>
      cmd === 'chat_get_conversations'
        ? Promise.resolve({ conversations: [{ id: 'topic', title: 'Shared', triage: { unread: true } }] })
        : read(id, cmd)) as typeof invokeOnEnvironment)
    const onNavigate = open()
    fireEvent.click(await screen.findByRole('button', { name: /Inbox · 3/ }))
    fireEvent.click(button(/Shared Unread PC/))
    expect(onNavigate).toHaveBeenCalledWith({ kind: 'conversation', environmentId: 'pc', id: 'topic' })
    expect(screen.queryByRole('button', { name: /Shared Unread Mac/ })).toBeNull()
  })

  it('distinguishes both host and Bot names even when the labels coincide', async () => {
    catalog(true)
    const onNavigate = open()
    await screen.findByText('PC project')
    fireEvent.click(button(/bot2 · Editor mac · Mac/))
    expect(onNavigate).toHaveBeenCalledWith({ kind: 'bot', environmentId: 'mac', id: 'bot2', homeConversationId: 'other' })
    fireEvent.click(button(/Editor pc · Mac/))
    expect(onNavigate).toHaveBeenLastCalledWith({ kind: 'bot', environmentId: 'pc', id: 'bot', homeConversationId: 'topic' })
  })

  it('disables stale data offline and drops blocked summaries without losing the primary', async () => {
    const host = catalog()
    const onNavigate = open()
    await screen.findByText('PC project')
    act(host.offline)
    fireEvent.click(button(/Editor Mac/))
    expect(onNavigate).not.toHaveBeenCalled()
    expect(screen.getByText(/Mac · Snapshot/)).toBeTruthy()
    act(host.block)
    expect(screen.queryByText('Mac project')).toBeNull()
    expect(button(/Editor PC/)).toBeTruthy()
  })

  it('cannot restore a removed environment when a pending read finishes late', async () => {
    const host = catalog()
    let resolve!: (items: unknown[]) => void
    const delayed = new Promise<unknown[]>(done => { resolve = done })
    vi.mocked(invokeOnEnvironment).mockImplementation(((id: string, cmd: string) =>
      id === 'mac' && cmd === 'device_pending_interactions' ? delayed : read(id, cmd)) as typeof invokeOnEnvironment)
    open()
    await screen.findByText('PC project')
    act(host.remove)
    await act(async () => { resolve([request]); await delayed })
    expect(screen.queryByText('Mac project')).toBeNull()
    fireEvent.click(button(/Inbox/))
    expect(screen.queryByText('Tool approval')).toBeNull()
  })

  it('keeps unrelated projects apart when paths are missing or outside the repository', () => {
    const entry = { environmentId: 'pc', workspaceRoot: '', title: 'Website' }
    const repo = { canonicalKey: 'identity', rootPath: '/repo' }
    expect(buildCrossMachineProjectGroups([
      { ...entry, id: 'a' }, { ...entry, id: 'b' },
      { ...entry, id: 'c', workspaceRoot: '/repo', repositoryIdentity: repo },
      { ...entry, id: 'd', workspaceRoot: '/other', repositoryIdentity: repo },
    ])).toHaveLength(4)
  })
})
