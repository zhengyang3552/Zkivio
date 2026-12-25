import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { RemoteHttpError } from '../api/environmentContracts'
import { selectEnvironmentView, setEnvironmentCapabilities } from '../api/environmentView'
import { LinkedEnvironments } from './LinkedEnvironments'
import { peerLinksApi } from '../api/peerHandoffContracts'
import { AppNoticeHost } from '../components/AppNotice'

vi.mock('../api/peerHandoffContracts', () => ({
  peerLinksApi: {
    list: vi.fn(),
    targets: vi.fn(async () => ({ targets: [] })),
    connectLegacy: vi.fn(async () => ({ linked: 'target', notified: true })),
    decideTask: vi.fn(async () => undefined),
    dismissRequest: vi.fn(),
    revokeIncoming: vi.fn(),
    invite: vi.fn(),
    link: vi.fn(),
    unlink: vi.fn(),
  },
}))

describe('Linked environments settings', () => {
  it('collects an invitation through a masked field and previews the full incoming task before approval', async () => {
    vi.mocked(peerLinksApi.list).mockResolvedValue({
      requests: [{ id: 'request', hint: 'Build machine', thread: 'source' }],
      incoming: [{ id: 'link', name: 'Build workspace', paired: true, repeatable_task: null,
        tasks: [{ id: 'task', title: 'Review source', text: 'Read the release metadata.', route: { agent: 'pi', project_id: 'release-project' }, output_schema: { type: 'string' } }] }],
    })
    render(<LinkedEnvironments zh={false} />)
    fireEvent.click(screen.getByRole('button', { name: 'Manage links' }))
    expect(await screen.findByText('Read the release metadata.')).toBeVisible()
    expect(screen.getByText('pi')).toBeVisible()
    expect(screen.getByText('release-project')).toBeVisible()
    expect(screen.getByText('Requested JSON result schema')).toBeVisible()
    expect(peerLinksApi.decideTask).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: 'Approve and run' }))
    await waitFor(() => expect(peerLinksApi.decideTask).toHaveBeenCalledWith('link', 'task', true))
    fireEvent.click(await screen.findByRole('button', { name: 'Enter invitation' }))
    const code = await screen.findByLabelText('Target invitation')
    expect(code).toHaveAttribute('type', 'password')
    fireEvent.change(code, { target: { value: 'test-only-private-invitation' } })
    fireEvent.change(screen.getByLabelText('Local forwarded port'), { target: { value: '30001' } })
    fireEvent.click(screen.getByRole('button', { name: 'Approve connection' }))
    await waitFor(() => expect(peerLinksApi.connectLegacy).toHaveBeenCalledWith('request', 'test-only-private-invitation', 30001))
    expect(await screen.findByText('Connected and notified the requesting conversation')).toBeVisible()
    expect(screen.queryByLabelText('Target invitation')).toBeNull()
  })

  it('retries consecutive list failures without toasts and stops polling when closed', async () => {
    vi.useFakeTimers()
    const list = vi.mocked(peerLinksApi.list).mockClear()
      .mockRejectedValueOnce(new Error('First network error'))
      .mockRejectedValueOnce(new Error('Second network error'))
      .mockResolvedValue({ incoming: [], requests: [{ id: 'new', hint: 'Recovered request', thread: 'sender' }] })
    try {
      render(<><AppNoticeHost lang="en" /><LinkedEnvironments zh={false} /></>)
      await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'Manage links' })) })
      expect(screen.getByRole('status')).toHaveTextContent('Could not refresh links. Retrying')
      await act(async () => { await vi.advanceTimersByTimeAsync(3000) })
      expect(screen.getByRole('status')).toHaveTextContent('Could not refresh links. Retrying')
      expect(screen.queryByRole('alert')).not.toBeInTheDocument()
      await act(async () => { await vi.advanceTimersByTimeAsync(3000) })
      expect(screen.getByText('Recovered request')).toBeVisible()
      expect(screen.queryByRole('status')).not.toBeInTheDocument()
      fireEvent.click(screen.getByRole('button', { name: 'Close' }))
      await act(async () => { await vi.advanceTimersByTimeAsync(6000) })
      expect(list).toHaveBeenCalledTimes(3)
    } finally {
      vi.useRealTimers()
    }
  })

  it('ignores a list response from the previous open session', async () => {
    let finish: (value: Awaited<ReturnType<typeof peerLinksApi.list>>) => void = () => {}
    vi.mocked(peerLinksApi.list)
      .mockImplementationOnce(() => new Promise(resolve => { finish = resolve }))
      .mockResolvedValue({ incoming: [], requests: [{ id: 'current', hint: 'Current request', thread: 'sender' }] })
    render(<LinkedEnvironments zh={false} />)
    fireEvent.click(screen.getByRole('button', { name: 'Manage links' }))
    fireEvent.click(screen.getByRole('button', { name: 'Close' }))
    fireEvent.click(screen.getByRole('button', { name: 'Manage links' }))
    expect(await screen.findByText('Current request')).toBeVisible()
    await act(async () => {
      finish({ incoming: [], requests: [{ id: 'stale', hint: 'Stale request', thread: 'sender' }] })
    })
    expect(screen.queryByText('Stale request')).not.toBeInTheDocument()
    expect(screen.getByText('Current request')).toBeVisible()
  })

  it('invokes remote peer unlink on connected owner host when manually unlinking and disambiguates duplicate device labels', async () => {
    const runtime = await import('../environment-runtime/public/index')
    const registry = runtime.getSharedEnvironmentRegistry()
    const invokeRpc = vi.fn(async () => ({ removed: true }))
    const fakeSession = {
      getSessionTier: () => 'owner_full_device',
      invokeRpc,
    }
    const snapSpy = vi.spyOn(registry, 'getSnapshot').mockReturnValue({
      defaultEnvironmentId: 'env-local',
      primaryLocalEnvironmentId: 'env-local',
      entries: [
        { target: { kind: 'PrimaryLocal', environmentId: 'env-local', label: 'Mac', httpBaseUrl: 'http://127.0.0.1:3773', wsBaseUrl: 'ws://127.0.0.1:3773' }, profile: null, enabled: true },
        { target: { kind: 'KivioLink', environmentId: 'env-remote-2', label: 'Mac' }, profile: null, enabled: true },
      ],
      states: {
        'env-local': { desired: true, network: 'online', phase: 'connected', stage: null, attempt: 1, generation: 1, lastFailure: null, retryAt: null, activeRouteId: 'primary-local', refusedRouteIds: [] },
        'env-remote-2': { desired: true, network: 'online', phase: 'connected', stage: null, attempt: 1, generation: 1, lastFailure: null, retryAt: null, activeRouteId: 'kivio-link', refusedRouteIds: [] },
      },
      cloudUser: null,
      cloudRelayUrl: '',
      cloudEnvironments: [],
      removedRelayEnvironmentIds: [],
      hiddenCloudEnvironments: [],
      weights: {},
      resources: {},
      serverConfigs: {},
      autoBalanceDrafts: false,
    })
    const supSpy = vi.spyOn(registry, 'getSupervisor').mockReturnValue({
      getSession: () => fakeSession,
    } as never)
    vi.mocked(peerLinksApi.list).mockResolvedValue({
      incoming: [],
      requests: [],
      outgoing: [
        {
          environmentId: 'env-remote-2',
          label: 'Mac',
          urls: ['https://relay.example/t/env-remote-2'],
          access: 'full_access',
          status: 'reachable',
          linkedAt: Date.now(),
          expiresAt: Date.now() + 3600_000,
        },
      ],
    })
    vi.mocked(peerLinksApi.unlink).mockResolvedValue({ removed: true, endedThere: true })

    try {
      render(<LinkedEnvironments zh={false} />)
      fireEvent.click(screen.getByRole('button', { name: 'Manage links' }))
      // Disambiguated label includes environment id prefix when two entries share "Mac"
      expect(await screen.findByText(/Mac/)).toBeVisible()
      fireEvent.click(await screen.findByRole('button', { name: 'Unlink' }))
      await waitFor(() => {
        expect(peerLinksApi.unlink).toHaveBeenCalledWith('env-remote-2')
        expect(invokeRpc).toHaveBeenCalledWith('kivio_peer_settings', {
          action: { action: 'unlink', environment_id: 'env-local' },
        })
      })
    } finally {
      snapSpy.mockRestore()
      supSpy.mockRestore()
    }
  })

  it('skips peerLinksApi calls in session_basic, stops polling on requires_full_device, and hides primaryLocal auto-sync controls on remote view', async () => {
    vi.mocked(peerLinksApi.targets).mockClear()
    vi.mocked(peerLinksApi.list).mockClear()
    setEnvironmentCapabilities({ sessionTier: 'session_basic', hostPhysicalTools: false })
    try {
      const { rerender } = render(<><AppNoticeHost lang="zh" /><LinkedEnvironments zh={true} /></>)
      expect(screen.queryByText(/OwnerFullDevice/)).toBeNull()
      fireEvent.click(screen.getByRole('button', { name: '管理连接' }))
      expect(await screen.findByText(/跨设备 Bot 链接需要全权设备 HTTPS\/DPoP 或 Kivio Link 会话/)).toBeVisible()
      expect(peerLinksApi.targets).not.toHaveBeenCalled()
      expect(peerLinksApi.list).not.toHaveBeenCalled()
      expect(screen.queryByRole('alert')).not.toBeInTheDocument()

      // Switch to owner_full_device on a remote view (primaryLocal: false) and return requires_full_device 403 -> stops polling cleanly
      vi.useFakeTimers()
      selectEnvironmentView('env-remote-view', false, null, {
        sessionTier: 'owner_full_device',
        hostPhysicalTools: false,
      })
      vi.mocked(peerLinksApi.list).mockRejectedValue(
        new RemoteHttpError(403, 'forbidden', { code: 'requires_full_device' }),
      )
      vi.mocked(peerLinksApi.targets).mockRejectedValue(
        new RemoteHttpError(403, 'forbidden', { code: 'requires_full_device' }),
      )
      rerender(<><AppNoticeHost lang="zh" /><LinkedEnvironments zh={true} /></>)
      await act(async () => { await Promise.resolve() })
      expect(peerLinksApi.list).toHaveBeenCalledTimes(1)
      await act(async () => { await vi.advanceTimersByTimeAsync(9000) })
      expect(peerLinksApi.list).toHaveBeenCalledTimes(1)
      expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    } finally {
      vi.useRealTimers()
      selectEnvironmentView('', true, null, { sessionTier: 'local_admin', hostPhysicalTools: true })
    }
  })
})

afterEach(() => {
  selectEnvironmentView('', true, null, { sessionTier: 'local_admin', hostPhysicalTools: true })
})
