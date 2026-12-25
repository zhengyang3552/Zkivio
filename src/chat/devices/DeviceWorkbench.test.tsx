import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
  botCommands, buildCrossMachineProjectGroups, getSharedEnvironmentRegistry, invokeOnEnvironment, normalizeShellSnapshot,
  preloadEditor, type EnvironmentRegistry, type ShellSnapshot,
} from '../../environment-runtime/public/index'
import { observeDeviceWorkbench, type DeviceDirectory } from './DeviceWorkbenchData'
import { DeviceWorkbench } from './DeviceWorkbench'
import { createDeviceInbox, DeviceInboxContext } from './deviceNotifications'

vi.mock('../../environment-runtime/public/index', async importOriginal => ({
  ...await importOriginal<typeof import('../../environment-runtime/public/index')>(),
  botCommands: vi.fn(),
  preloadEditor: vi.fn(),
  getSharedEnvironmentRegistry: vi.fn(),
  invokeOnEnvironment: vi.fn(),
}))

const request = { conversationId: 'topic', runId: 'run', interactionId: 'tool', kind: 'approval' }

function catalog(sameNames = false, session: object = {}) {
  let notify = () => {}
  let update = () => {}
  let remote: ShellSnapshot = normalizeShellSnapshot({
    projects: [{ id: 'repo', name: 'Mac project', root_path: '/private/work/web' }],
    bots: [{ id: 'bot', name: 'Editor', homeConversationId: 'topic', needsYouCount: 1, avatar: '🌿' },
      ...(sameNames ? [{ id: 'bot2', name: 'Editor', homeConversationId: 'other' }] : [])],
    threads: [{ id: 'topic', title: 'Shared', projectId: 'repo' }],
  })
  let failed = false
  const controller = {
    subscribe: (listener: () => void) => { update = listener; return () => { update = () => {} } },
    getState: () => ({ snapshot: remote, status: connected && !failed ? 'live' : 'cached', error: failed ? 'failed' : null }),
    retrySynchronization: vi.fn(() => { failed = false; update() }),
    getSnapshotTime: () => 1712345678000,
  }
  let connected = true
  let paired = true
  let blocked = false
  const mac = { target: { label: 'Mac', environmentId: 'mac' }, enabled: true }
  const primary = { target: { label: sameNames ? 'Mac' : 'PC', environmentId: 'pc' }, enabled: true }
  const registry = {
    subscribe: (listener: () => void) => { notify = listener; return () => { notify = () => {} } },
    getSnapshot: () => ({ entries: paired ? [primary, mac] : [primary], states: { mac: { phase: blocked ? 'blocked' : 'connected' } } }),
    getShellController: (id: string) => id === 'mac' && paired ? controller : undefined,
    getSupervisor: (id: string) => id === 'mac' ? { getSession: () => connected ? session : null } : undefined,
    isEmbeddedPrimaryLocal: (id: string) => id === 'pc',
  }
  vi.mocked(getSharedEnvironmentRegistry).mockReturnValue(registry as unknown as EnvironmentRegistry)
  return {
    failSync() { failed = true; update() },
    retry: controller.retrySynchronization,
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

  it('distinguishes a missed probe from a failed directory and retries only on manual refresh', async () => {
    const probe = vi.fn().mockRejectedValueOnce(new Error('timeout')).mockResolvedValue(undefined)
    const devices = catalog(false, {
      prepared: { target: { kind: 'KivioLink' } }, ready: Promise.resolve({}), probe,
    })
    open()
    await screen.findByText(/Probe unanswered · Link/)
    act(() => devices.failSync())
    await screen.findByText(/Directory sync failed. Refresh to retry · Link/)
    expect(devices.retry).not.toHaveBeenCalled()
    fireEvent.click(button(/Refresh/))
    await screen.findByText(/Link · \d+ ms/)
    expect(devices.retry).toHaveBeenCalledOnce()
  })

  it('shows the actual route, host version and latency only for an active workbench session', async () => {
    const probe = vi.fn().mockResolvedValue(undefined)
    const devices = catalog(false, {
      prepared: { target: { kind: 'KivioLink' }, descriptor: { serverVersion: '4.0.6' } },
      ready: Promise.resolve({ workspaceWatch: true }), probe,
    })
    const sidebar = observeDeviceWorkbench(getSharedEnvironmentRegistry(), () => {}, 'sidebar')
    await waitFor(() => {
      expect(invokeOnEnvironment).toHaveBeenCalledWith('pc', 'chat_get_conversations', { offset: 0, limit: 80, sidebar: true })
    })
    sidebar.dispose()
    expect(probe).not.toHaveBeenCalled()
    open()
    const route = await screen.findByText(/Link · 4\.0\.6 · \d+ ms/)
    expect(invokeOnEnvironment).toHaveBeenCalledWith('pc', 'chat_get_conversations', { offset: 0, limit: 150 })
    expect(route.closest('[title]')?.getAttribute('title')).toContain('Live file updates')
    expect(probe).toHaveBeenCalledOnce()
    act(() => devices.offline())
    expect(screen.queryByText(/Link · 4\.0\.6/)).toBeNull()
  })

  it('ignores a measurement returned after the device went offline', async () => {
    let done!: () => void
    const probe = vi.fn(() => new Promise<void>(resolve => { done = resolve }))
    const devices = catalog(false, {
      prepared: { target: { kind: 'Direct' }, descriptor: { serverVersion: '4.0.7' } },
      ready: Promise.resolve({}), probe,
    })
    open()
    await screen.findByText('Direct · 4.0.7')
    await waitFor(() => expect(probe).toHaveBeenCalledOnce())
    await act(async () => { devices.offline(); done() })
    expect(screen.queryByText(/4\.0\.7/)).toBeNull()
  })

  it('reads row positions once per background session and ignores late results after an edit or disconnect', async () => {
    const fixture = catalog()
    let finish!: () => void
    vi.mocked(invokeOnEnvironment).mockImplementation((async (id: string, cmd: string) => {
      if (cmd !== 'chat_get_conversation_pins') return read(id, cmd)
      return new Promise<unknown>(resolve => { finish = () => resolve({ success: true, pins: { repo: [{ id: 'topic', row: 0 }] } }) })
    }) as typeof invokeOnEnvironment)
    let hosts: DeviceDirectory[] = []
    const observer = observeDeviceWorkbench(getSharedEnvironmentRegistry(), value => { hosts = value }, 'sidebar')
    const mac = () => hosts.find(host => host.environmentId === 'mac')!
    try {
      const remember = mac().rememberPins!
      const edited = { repo: [{ id: 'topic', row: 3 }] }
      remember(edited, [{ id: 'topic', updated_at: 222, pinned: false }])
      expect(mac().snapshot?.threads[0]).toMatchObject({ updatedAt: 222, pinned: false })
      fixture.rename()
      expect(mac().snapshot?.threads[0].updatedAt).not.toBe(222)
      finish()
      await act(async () => {})
      expect(mac().conversationPins).toEqual(edited)
      expect(vi.mocked(invokeOnEnvironment).mock.calls.filter(([, cmd]) => cmd === 'chat_get_conversation_pins'))
        .toEqual([['mac', 'chat_get_conversation_pins', {}]])
      fixture.offline()
      remember(edited)
      expect(mac().conversationPins).toBeUndefined()
    } finally { observer.dispose() }
  })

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

  it('preloads a likely destination on sustained hover and keyboard focus without navigating', async () => {
    catalog()
    const navigate = open()
    const project = await screen.findByRole('button', { name: /^Mac project/ })
    vi.useFakeTimers()
    try {
      fireEvent.pointerEnter(project)
      vi.advanceTimersByTime(80)
      fireEvent.pointerLeave(project)
      vi.advanceTimersByTime(300)
      expect(preloadEditor).not.toHaveBeenCalled()
      fireEvent.pointerEnter(project)
      vi.advanceTimersByTime(120)
      expect(preloadEditor).toHaveBeenCalledWith('mac')
      fireEvent.focus(project)
      vi.advanceTimersByTime(120)
      expect(preloadEditor).toHaveBeenCalledTimes(2)
      expect(navigate).not.toHaveBeenCalled()
    } finally {
      vi.useRealTimers()
    }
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

  it('excludes paused failed tasks from inbox, filters archived/deleted notifications, and localizes Chinese running badges', async () => {
    catalog()
    vi.mocked(invokeOnEnvironment).mockImplementation(((id: string, cmd: string) => {
      if (cmd === 'scheduled_tasks_snapshot') {
        return Promise.resolve({
          tasks: [
            { id: 'paused-fail', name: '已暂停故障任务', enabled: false, lastRunStatus: 'failed' },
            { id: 'active-run', name: '定时巡检', enabled: true },
          ],
          liveRuns: id === 'pc' ? [{ taskId: 'active-run', status: 'running' }] : [],
        })
      }
      if (cmd === 'chat_get_conversations') {
        return Promise.resolve({
          conversations: [
            { id: 'topic', title: 'Shared' },
            { id: 'archived-conv', title: '已归档会话', archived: true },
          ],
        })
      }
      return read(id, cmd)
    }) as typeof invokeOnEnvironment)

    const center = createDeviceInbox()
    const pc = {
      items: [
        { id: 'n-ok', conversationId: 'topic', kind: 'completed' as const, createdAt: Date.now(), read: false },
        { id: 'n-arch', conversationId: 'archived-conv', kind: 'completed' as const, createdAt: Date.now(), read: false },
        { id: 'n-del', conversationId: 'deleted-conv', kind: 'completed' as const, createdAt: Date.now(), read: false },
      ],
      unread: 3,
      notificationsEnabled: false,
    }
    vi.spyOn(center, 'snapshot').mockReturnValue({ feeds: new Map([['pc', pc]]), unread: 3 })

    render(
      <DeviceInboxContext.Provider value={center}>
        <DeviceWorkbench lang="zh" initialInbox onNavigate={vi.fn()} onClose={vi.fn()} />
      </DeviceInboxContext.Provider>,
    )

    // Active conversation notification is kept; archived & deleted notifications are filtered out
    expect(await screen.findByRole('button', { name: /Shared.*回复完成/ })).toBeVisible()
    expect(screen.queryByText('已归档会话')).toBeNull()
    expect(screen.queryByText('未命名对话')).toBeNull()
    // Paused failed task is NOT pushed into Inbox
    expect(screen.queryByText('已暂停故障任务')).toBeNull()

    // Tasks tab shows localized "运行中" badge instead of hardcoded "Running"
    fireEvent.click(button(/^任务$/))
    expect(await screen.findByText('运行中')).toBeVisible()
    expect(screen.queryByText('Running')).toBeNull()
  })

  it('refreshes cloud discovery + backed-off supervisors, shows approval_pending code, and renders guidance bar for empty/hidden devices', async () => {
    const refreshCloudEnvironments = vi.fn(async () => [])
    const retryEnvironment = vi.fn()
    const adoptAllRemovedCloudEnvironments = vi.fn(async () => {})
    let snapshot: Record<string, unknown> = {
      primaryLocalEnvironmentId: 'pc',
      entries: [
        { target: { kind: 'PrimaryLocal', label: 'PC', environmentId: 'pc' }, enabled: true },
        { target: { kind: 'KivioLink', label: 'ZMair', environmentId: 'mac' }, enabled: true },
      ],
      states: {
        mac: {
          phase: 'backoff',
          lastFailure: {
            _tag: 'ConnectionTransientError',
            reason: 'approval-pending',
            verificationCode: 'ABCD-1234',
            detail: 'Approve this device',
          },
        },
      },
      cloudUser: { id: 'u1', email: 'me@example.org' },
      hiddenCloudEnvironments: [{ environmentId: 'hidden-1', label: 'Old Mac', status: 'online' }],
    }
    let notify = () => {}
    vi.mocked(getSharedEnvironmentRegistry).mockReturnValue({
      subscribe: (listener: () => void) => { notify = listener; return () => { notify = () => {} } },
      getSnapshot: () => snapshot,
      getShellController: () => undefined,
      getSupervisor: () => ({ getSession: () => null }),
      isEmbeddedPrimaryLocal: (id: string) => id === 'pc',
      refreshCloudEnvironments,
      retryEnvironment,
      adoptAllRemovedCloudEnvironments,
    } as unknown as EnvironmentRegistry)

    const onClose = vi.fn()
    render(<DeviceWorkbench lang="zh" onNavigate={vi.fn()} onClose={onClose} />)

    // Approval pending code is surfaced visibly without truncate and without duplicating in tooltip title
    const outgoingApproval = await screen.findByText(/等待对端批准 · 验证码 ABCD-1234/, { selector: '.dw-connection' })
    expect(outgoingApproval).toBeVisible()
    expect(outgoingApproval.className).not.toContain('truncate')
    const tooltip = outgoingApproval.closest('[title]')?.getAttribute('title') ?? ''
    expect(tooltip.match(/ABCD-1234/g)).toHaveLength(1)
    // Hidden device guidance bar offers 1-click restore
    expect(screen.getByText('有 1 台同账号设备已被隐藏')).toBeVisible()
    fireEvent.click(button(/一键恢复显示/))
    expect(adoptAllRemovedCloudEnvironments).toHaveBeenCalledOnce()

    // Refresh button triggers both cloud discovery refresh and backoff supervisor retry
    fireEvent.click(button(/^刷新$/))
    expect(refreshCloudEnvironments).toHaveBeenCalledOnce()
    expect(retryEnvironment).toHaveBeenCalledWith('mac')

    // Signed-out single-device state shows link to Remote Access settings
    snapshot = {
      primaryLocalEnvironmentId: 'pc',
      entries: [{ target: { kind: 'PrimaryLocal', label: 'PC', environmentId: 'pc' }, enabled: true }],
      states: {},
      cloudUser: null,
      hiddenCloudEnvironments: [],
    }
    act(() => notify())
    expect(await screen.findByText(/尚未登录 Kivio Link/)).toBeVisible()
    fireEvent.click(button(/前往远程访问设置/))
    expect(onClose).toHaveBeenCalledOnce()
    expect(window.location.hash).toBe('#chat/settings?tab=remote')
  })

  it('shows incoming pending device approvals at the top of Connections on desktop with 1-click Approve', async () => {
    const envContracts = await import('../../api/environmentContracts')
    const tauriSpy = vi.spyOn(envContracts, 'safeIsTauriRuntime').mockReturnValue(true)
    const pendingSnap = envContracts.normalizeKivioLinkHostSnapshot({
      environmentId: 'pc',
      label: 'PC',
      enabled: true,
      linked: true,
      tunnelConnected: true,
      requireConnectDeviceApproval: true,
      pendingDevices: [
        { proofKeyThumbprint: 'tp-phone-1', verificationCode: 'M4N5-P6Q7', label: 'iPhone 16' },
      ],
      approvedDevices: [],
    })
    const subSpy = vi.spyOn(envContracts.hostKivioLinkApi, 'subscribeChanged').mockResolvedValue(() => {})
    const snapSpy = vi.spyOn(envContracts.hostKivioLinkApi, 'snapshot').mockResolvedValue(pendingSnap)
    const approveSpy = vi.spyOn(envContracts.hostKivioLinkApi, 'approveDevice').mockResolvedValue({
      ...pendingSnap,
      pendingDevices: [],
    })
    try {
      catalog()
      render(<DeviceWorkbench lang="zh" onNavigate={vi.fn()} onClose={vi.fn()} />)
      expect(await screen.findByText('待本机批准 · iPhone 16')).toBeVisible()
      const codeEl = screen.getByText('验证码 M4N5-P6Q7')
      expect(codeEl).toBeVisible()
      expect(codeEl.className).not.toContain('truncate')
      fireEvent.click(screen.getByRole('button', { name: '批准' }))
      await waitFor(() => {
        expect(approveSpy).toHaveBeenCalledWith('tp-phone-1')
        expect(screen.queryByText('待本机批准 · iPhone 16')).toBeNull()
      })
    } finally {
      tauriSpy.mockRestore()
      subSpy.mockRestore()
      snapSpy.mockRestore()
      approveSpy.mockRestore()
    }
  })

  it('excludes hidden Bot Group seat conversations (conv_bgs_*) from workbench threads and pending interactions', async () => {
    pending = [
      { conversationId: 'conv_bgs_seat_1', runId: 'run-seat', interactionId: 'ia-seat', kind: 'approval' },
      { conversationId: 'topic', runId: 'run-real', interactionId: 'ia-real', kind: 'approval' },
    ]
    vi.mocked(invokeOnEnvironment).mockImplementation((async (id: string, cmd: string) => {
      if (cmd === 'chat_get_conversations') {
        return {
          conversations: [
            { id: 'conv-real-1', title: 'Real Topic', updated_at: 20, created_at: 10, archived: false },
            { id: 'conv_bgs_seat_1', title: 'Hidden Group Seat', updated_at: 30, created_at: 11, archived: false, isRunning: true },
          ],
        }
      }
      return read(id, cmd)
    }) as typeof invokeOnEnvironment)

    catalog()
    render(<DeviceWorkbench lang="zh" initialInbox onNavigate={vi.fn()} onClose={vi.fn()} />)
    expect(await screen.findByText('Shared')).toBeVisible()
    expect(screen.queryByText('未命名对话')).toBeNull()
    expect(screen.queryByText('Hidden Group Seat')).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: /目录/ }))
    expect(await screen.findByText('Real Topic')).toBeVisible()
    expect(screen.queryByText('Hidden Group Seat')).toBeNull()
  })
})
