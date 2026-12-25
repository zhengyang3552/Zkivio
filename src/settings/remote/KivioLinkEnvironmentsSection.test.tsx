import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { setEnvironmentCapabilities } from '../../api/environmentView'
import { RemoteWebSessionContext } from '../../components/remoteWebSession'
import {
  desktopDirectDiscoveryApi,
  desktopPreviewTunnelApi,
  hostKivioLinkApi,
  kivioLinkCloudApi,
  KivioLinkHttpError,
  normalizeKivioLinkHostSnapshot,
} from '../../api/environmentContracts'
import { api } from '../../api/tauri'
import {
  getSharedEnvironmentRegistry,
  resetSharedEnvironmentRegistryForTest,
  type ConnectionCatalogEntry,
  type EnvironmentSupervisor,
} from '../../environment-runtime/public/index'
import { KivioLinkEnvironmentsSection } from './KivioLinkEnvironmentsSection'

describe('KivioLinkEnvironmentsSection UI', () => {
  function stubDesktop() {
    const winRecord = window as unknown as Record<string, unknown>
    winRecord.__TAURI_INTERNALS__ = {
      invoke: async (command: string) => {
        if (command === 'kivio_primary_local_info') {
          return {
            environmentId: 'env-local-mac',
            label: 'Local Mac',
            httpBaseUrl: 'http://127.0.0.1:3773',
            wsBaseUrl: 'ws://127.0.0.1:3773',
            reusedDaemon: false,
          }
        }
        if (command === 'kivio_client_store_read') return null
        if (command === 'kivio_client_store_write') return null
        throw new Error(`Unexpected desktop command: ${command}`)
      },
    }
  }

  beforeEach(() => {
    resetSharedEnvironmentRegistryForTest()
    // The web sign-in writes a catalog and cloud session. A new registry alone
    // would restore them and refresh the previous test's account on startup.
    localStorage.clear()
    vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new Error('Unexpected network request')))
  })

  afterEach(() => {
    cleanup()
    setEnvironmentCapabilities({ sessionTier: 'local_admin', hostPhysicalTools: true })
    resetSharedEnvironmentRegistryForTest()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
    localStorage.clear()
  })

  it('signs into Kivio Link via Google OAuth Device Flow, auto-adopts account environments, and supports 1-click Pair directly & route controls', async () => {
    vi.spyOn(kivioLinkCloudApi, 'status').mockResolvedValue({
      ok: true,
      passwordAuthEnabled: false,
      oauthProviders: [
        { id: 'google', enabled: true },
        { id: 'github', enabled: true },
      ],
    })
    const startDeviceSpy = vi.spyOn(kivioLinkCloudApi, 'startDeviceAuth').mockResolvedValue({
      deviceCode: 'dc-live-1',
      userCode: 'K7M9-P4Q2',
      verificationUri: 'https://link.kivio-desktop.xyz/device',
      verificationUriComplete:
        'https://link.kivio-desktop.xyz/device?user_code=K7M9-P4Q2',
      expiresIn: 600,
      interval: 0,
    })

    let pollCount = 0
    let allowApproval = false
    const pollSpy = vi.spyOn(kivioLinkCloudApi, 'pollDeviceToken').mockImplementation(async () => {
      pollCount += 1
      if (!allowApproval || pollCount < 2) {
        return { status: 'pending' }
      }
      return {
        status: 'approved',
        accessToken: 'cloud-tok-123',
        tokenType: 'Bearer',
        expiresIn: 86_400,
      }
    })
    const meSpy = vi.spyOn(kivioLinkCloudApi, 'me').mockResolvedValue({
      id: 'u-1',
      email: 'dev@eastforce.io',
      displayName: 'Dev',
      emailVerified: true,
    })
    vi.spyOn(kivioLinkCloudApi, 'listEnvironments').mockResolvedValue([
      {
        environmentId: 'env-cloud-rig',
        label: 'Cloud Linux Rig',
        status: 'online',
        descriptor: {
          environmentId: 'env-cloud-rig',
          label: 'Cloud Linux Rig',
          serverVersion: '4.1.0',
          protocolVersion: 1,
          platform: { os: 'linux', arch: 'x86_64' },
          alwaysOn: true,
          capabilities: {},
        },
      },
    ])
    vi.spyOn(kivioLinkCloudApi, 'listHostRequests').mockResolvedValue([])
    vi.spyOn(kivioLinkCloudApi, 'connectEnvironment').mockRejectedValue(new Error('Test host offline'))
    vi.spyOn(kivioLinkCloudApi, 'watchEnvironmentEvents').mockRejectedValue(
      new KivioLinkHttpError({ status: 404, message: 'Not Found' }),
    )

    const openWindowSpy = vi.spyOn(window, 'open').mockImplementation(() => null)
    const writeTextMock = vi.fn(async () => {})
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText: writeTextMock },
    })

    const registry = getSharedEnvironmentRegistry()
    const setSessionSpy = vi.spyOn(registry, 'setCloudSession')
    const pairDirectlySpy = vi
      .spyOn(registry, 'pairLearnedRouteDirectly')
      .mockResolvedValue({
        target: {
          kind: 'KivioLink',
          environmentId: 'env-cloud-rig',
          label: 'Cloud Linux Rig',
        },
        profile: null,
        enabled: true,
      })

    render(<KivioLinkEnvironmentsSection lang="en" />)

    // Email & password inputs are completely gone
    expect(screen.queryByPlaceholderText(/email/i)).toBeNull()
    expect(screen.queryByPlaceholderText(/password/i)).toBeNull()

    expect(screen.queryByLabelText('Kivio Link server URL')).toBeNull()
    const serverSettings = screen.getByRole('button', { name: 'Customize server URL' })
    fireEvent.click(serverSettings)
    expect(screen.getByLabelText('Kivio Link server URL')).toBeTruthy()
    fireEvent.click(serverSettings)
    const googleBtn = screen.getByRole('button', { name: /continue with google/i })
    expect(screen.getByRole('button', { name: /continue with github/i })).toBeTruthy()
    fireEvent.click(googleBtn)

    const expectedGoogleUrl =
      'https://link.kivio-desktop.xyz/api/v1/auth/google/start?user_code=K7M9-P4Q2&prompt=select_account'

    await waitFor(() => {
      expect(startDeviceSpy).toHaveBeenCalledWith({
        relayUrl: 'https://link.kivio-desktop.xyz',
        clientId: 'kivio-web',
        scope: 'environments:all',
      }, expect.any(AbortSignal))
      expect(openWindowSpy).toHaveBeenCalledWith(
        expectedGoogleUrl,
        '_blank',
        'noopener,noreferrer',
      )
      expect(screen.getByText('K7M9-P4Q2')).toBeTruthy()
    })

    // Test Open sign-in page & Copy link buttons while authorization is pending
    fireEvent.click(screen.getByRole('button', { name: /open sign-in page/i }))
    expect(openWindowSpy).toHaveBeenCalledTimes(2)

    fireEvent.click(screen.getByRole('button', { name: /copy link/i }))
    await waitFor(() => {
      expect(writeTextMock).toHaveBeenCalledWith(expectedGoogleUrl)
    })

    allowApproval = true

    await waitFor(() => {
      expect(pollSpy).toHaveBeenCalled()
      expect(meSpy).toHaveBeenCalledWith(
        {
          relayUrl: 'https://link.kivio-desktop.xyz',
          accessToken: 'cloud-tok-123',
        },
        expect.any(AbortSignal),
      )
      expect(setSessionSpy).toHaveBeenCalledTimes(1)
      expect(screen.getByText('Cloud Linux Rig')).toBeTruthy()
      // Adoption signs a DPoP proof asynchronously. Keep the relay mock alive
      // until this connection attempt has passed that boundary.
      expect(kivioLinkCloudApi.connectEnvironment).toHaveBeenCalled()
    })
    expect(fetch).not.toHaveBeenCalled()

    // Add a learned relay route to verify the "Pair directly" action renders and fires
    const entriesMap = (registry as unknown as { entries: Map<string, ConnectionCatalogEntry> })
      .entries
    const existing = entriesMap.get('env-cloud-rig')!
    entriesMap.set('env-cloud-rig', {
      ...existing,
      alternateRoutes: [
        {
          target: {
            kind: 'Direct',
            environmentId: 'env-cloud-rig',
            label: 'Cloud Linux Rig',
            connectionId: 'learned:env-cloud-rig:http://192.168.1.90:8787',
          },
          profile: {
            kind: 'DirectProfile',
            connectionId: 'learned:env-cloud-rig:http://192.168.1.90:8787',
            environmentId: 'env-cloud-rig',
            label: 'Cloud Linux Rig',
            httpBaseUrl: 'http://192.168.1.90:8787',
            wsBaseUrl: 'ws://192.168.1.90:8787',
            learned: true,
            authorization: 'kivio-link',
          },
        },
      ],
    })
    const statesMap = (registry as unknown as { states: Map<string, unknown> }).states
    statesMap.set('env-cloud-rig', {
      phase: 'connected',
      desired: true,
      network: 'online',
      stage: null,
      attempt: 1,
      generation: 1,
      lastFailure: null,
      retryAt: null,
      activeRouteId: 'kivio-link',
      refusedRouteIds: [],
    })
    ;(registry as unknown as { notify: () => void }).notify()

    expect(screen.queryByRole('button', { name: /switch here/i })).toBeNull()
    expect(screen.queryByText('Active')).toBeNull()
    expect(screen.queryByRole('button', { name: /remove cloud linux rig/i })).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: /device details for cloud linux rig/i }))
    expect(screen.getByRole('button', { name: /remove cloud linux rig/i })).toBeTruthy()
    const pairDirectBtn = await screen.findByRole('button', { name: /pair directly/i })
    fireEvent.click(pairDirectBtn)

    await waitFor(() => {
      expect(pairDirectlySpy).toHaveBeenCalledWith(
        'env-cloud-rig',
        'learned:env-cloud-rig:http://192.168.1.90:8787',
      )
    })
  })

  it('reflects provider availability from GET /api/v1/status and uses api.openExternal + Cancel on Desktop', async () => {
    stubDesktop()
    try {
      vi.spyOn(hostKivioLinkApi, 'snapshot').mockRejectedValue(new Error('not started'))
      vi.spyOn(hostKivioLinkApi, 'subscribeChanged').mockResolvedValue(() => {})
      vi.spyOn(desktopPreviewTunnelApi, 'list').mockResolvedValue([])
      vi.spyOn(kivioLinkCloudApi, 'status').mockResolvedValue({
        ok: true,
        oauthProviders: [
          { id: 'google', enabled: false },
          { id: 'github', enabled: true },
        ],
      })
      vi.spyOn(kivioLinkCloudApi, 'startDeviceAuth').mockResolvedValue({
        deviceCode: 'dc-gh-9',
        userCode: 'GH22-XY88',
        verificationUri: 'https://link.kivio-desktop.xyz/device',
        verificationUriComplete:
          'https://link.kivio-desktop.xyz/device?user_code=GH22-XY88',
        expiresIn: 600,
        interval: 4,
      })
      vi.spyOn(kivioLinkCloudApi, 'pollDeviceToken').mockResolvedValue({ status: 'pending' })
      const openExternalSpy = vi.spyOn(api, 'openExternal').mockResolvedValue(undefined)

      await getSharedEnvironmentRegistry().start()
      render(<KivioLinkEnvironmentsSection lang="zh" />)

      const googleBtn = screen.getByRole('button', { name: '使用 Google 登录' }) as HTMLButtonElement
      const githubBtn = screen.getByRole('button', { name: '使用 GitHub 登录' }) as HTMLButtonElement

      await waitFor(() => {
        expect(googleBtn.disabled).toBe(true)
        expect(githubBtn.disabled).toBe(false)
        expect(screen.getByText(/暂未启用 Google 登录/)).toBeTruthy()
      })

      fireEvent.click(githubBtn)

      await waitFor(() => {
        expect(openExternalSpy).toHaveBeenCalledWith(
          'https://link.kivio-desktop.xyz/api/v1/auth/github/start?user_code=GH22-XY88',
        )
        expect(screen.getByText('GH22-XY88')).toBeTruthy()
      })

      fireEvent.click(screen.getByRole('button', { name: '取消' }))
      expect(screen.queryByText('GH22-XY88')).toBeNull()
    } finally {
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
    }
  })

  it('renders flat Rust KivioLinkHostSnapshot on Desktop and passes previewWsUrl + dpopToken when opening a preview tunnel', async () => {
    stubDesktop()
    try {
      const flatSnap = normalizeKivioLinkHostSnapshot({
        environmentId: 'env-local-mac',
        hostKeyThumbprint: 'hk-1',
        enabled: true,
        linked: true,
        tunnelConnected: true,
        relayUrl: 'https://link.kivio-desktop.xyz',
        label: 'Local Mac',
        requireConnectDeviceApproval: true,
        pendingDeviceApprovals: [
          { thumbprint: 'tp-dev-1', verificationCode: 'C9D8-E7F6', label: 'iPad Pro' },
        ],
        approvedDevices: [],
      })
      vi.spyOn(kivioLinkCloudApi, 'status').mockResolvedValue({ ok: true })
      vi.spyOn(hostKivioLinkApi, 'snapshot').mockResolvedValue(flatSnap)
      vi.spyOn(hostKivioLinkApi, 'subscribeChanged').mockResolvedValue(() => {})
      const approveSpy = vi.spyOn(hostKivioLinkApi, 'approveDevice').mockResolvedValue({
        ...flatSnap,
        pendingDevices: [],
        approvedDevices: [
          {
            proofKeyThumbprint: 'tp-dev-1',
            verificationCode: 'C9D8-E7F6',
            label: 'iPad Pro',
            approvedAt: Date.now(),
          },
        ],
      })
      vi.spyOn(desktopPreviewTunnelApi, 'list').mockResolvedValue([])
      const openTunnelSpy = vi.spyOn(desktopPreviewTunnelApi, 'open').mockResolvedValue({
        tunnelId: 'tun-99',
        environmentId: 'env-remote-ws',
        remotePort: 3000,
        localPort: 10888,
        localSocksAddr: '127.0.0.1:10888',
        activeConnections: 0,
        createdAt: Date.now(),
      })

      const registry = getSharedEnvironmentRegistry()
      await registry.start()
      expect(registry.getCloudAccessToken()).toBeNull()
      const entriesMap = (registry as unknown as { entries: Map<string, ConnectionCatalogEntry> })
        .entries
      entriesMap.set('env-remote-ws', {
        target: {
          kind: 'KivioLink',
          environmentId: 'env-remote-ws',
          label: 'Remote Workstation',
        },
        profile: null,
        enabled: true,
      })
      vi.spyOn(registry, 'getSupervisor').mockReturnValue({
        getPrepared: () => ({
          environmentId: 'env-remote-ws',
          label: 'Remote Workstation',
          target: {
            kind: 'KivioLink',
            environmentId: 'env-remote-ws',
            label: 'Remote Workstation',
          },
          httpBaseUrl: 'https://link.kivio-desktop.xyz/t/env-remote-ws/',
          socketUrl: 'wss://link.kivio-desktop.xyz/t/env-remote-ws/ws/v1',
          httpAuthorization: {
            kind: 'Dpop',
            accessToken: 'dpop-session-tok-77',
            expiresAtEpochMs: Date.now() + 3600_000,
          },
        }),
      } as unknown as EnvironmentSupervisor)
      ;(registry as unknown as { notify: () => void }).notify()

      render(<KivioLinkEnvironmentsSection lang="en" />)

      await waitFor(() => {
        expect(screen.getByText('C9D8-E7F6')).toBeTruthy()
      })

      const approveBtns = screen.getAllByRole('button', { name: /^approve$/i })
      fireEvent.click(approveBtns[0]!)
      await waitFor(() => {
        expect(approveSpy).toHaveBeenCalledWith('tp-dev-1')
      })

      fireEvent.click(screen.getByText('Advanced settings'))
      const openTunnelBtn = screen.getByRole('button', { name: /open preview tunnel/i })
      fireEvent.click(openTunnelBtn)

      await waitFor(() => {
        expect(openTunnelSpy).toHaveBeenCalledWith({
          environmentId: 'env-remote-ws',
          remotePort: 3000,
          previewWsUrl:
            'wss://link.kivio-desktop.xyz/t/env-remote-ws/api/v1/preview/tunnel',
          dpopToken: 'dpop-session-tok-77',
        })
      })
      expect(fetch).not.toHaveBeenCalled()
    } finally {
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
    }
  })

  it('auto-discovers LAN and Tailscale hosts when opening Add device and pre-fills the chosen URL', async () => {
    stubDesktop()
    try {
      vi.spyOn(hostKivioLinkApi, 'snapshot').mockRejectedValue(new Error('not started'))
      vi.spyOn(hostKivioLinkApi, 'subscribeChanged').mockResolvedValue(() => {})
      vi.spyOn(desktopPreviewTunnelApi, 'list').mockResolvedValue([])
      const discoverSpy = vi
        .spyOn(desktopDirectDiscoveryApi, 'discoverNearby')
        .mockResolvedValue([
          {
            environmentId: 'env-zhy',
            label: 'ZHY',
            source: 'lan+tailscale',
            httpBaseUrl: 'https://zhy.tail1234.ts.net',
            alternateUrls: ['http://192.168.1.25:3773'],
            tailscaleHttpsUrl: 'https://zhy.tail1234.ts.net',
            os: 'windows',
            machine: 'desktop',
            version: '4.0.8',
          },
        ])

      await getSharedEnvironmentRegistry().start()
      render(<KivioLinkEnvironmentsSection lang="zh" />)

      fireEvent.click(screen.getByRole('button', { name: '添加设备' }))
      await waitFor(() => {
        expect(discoverSpy).toHaveBeenCalledOnce()
        expect(screen.getByText('ZHY')).toBeTruthy()
        expect(screen.getByText('局域网 + Tailscale')).toBeTruthy()
        expect(screen.getByText('HTTPS')).toBeTruthy()
      })

      fireEvent.click(screen.getByRole('button', { name: '选用' }))
      const input = screen.getByLabelText('配对链接或主机地址') as HTMLInputElement
      expect(input.value).toBe('https://zhy.tail1234.ts.net')
    } finally {
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
    }
  })

  it('surfaces weak-Cookie vs full-device DPoP session tier guidance in Remote Web session card', () => {
    const webCtx = { status: 'connected' as const, busy: false, error: '', signOut: vi.fn(async () => {}) }
    setEnvironmentCapabilities({ sessionTier: 'session_basic', hostPhysicalTools: false })
    const { rerender } = render(
      <RemoteWebSessionContext.Provider value={webCtx}>
        <KivioLinkEnvironmentsSection lang="zh" />
      </RemoteWebSessionContext.Provider>,
    )
    expect(screen.getByText(/局域网 Cookie 基础会话/)).toBeTruthy()
    expect(screen.getByText(/HTTPS\/DPoP/)).toBeTruthy()

    setEnvironmentCapabilities({ sessionTier: 'owner_full_device', hostPhysicalTools: false })
    rerender(
      <RemoteWebSessionContext.Provider value={webCtx}>
        <KivioLinkEnvironmentsSection lang="zh" />
      </RemoteWebSessionContext.Provider>,
    )
    expect(screen.getByText(/全权设备会话 · DPoP/)).toBeTruthy()
  })

  it('rolls back pendingOrders when reorderRoutes fails and clears dragging state on dragEnd', async () => {
    const registry = getSharedEnvironmentRegistry()
    const entriesMap = (registry as unknown as { entries: Map<string, ConnectionCatalogEntry> }).entries
    entriesMap.set('env-reorder', {
      target: {
        kind: 'KivioLink',
        environmentId: 'env-reorder',
        label: 'Reorder Rig',
      },
      profile: null,
      enabled: true,
      alternateRoutes: [
        {
          target: {
            kind: 'Direct',
            environmentId: 'env-reorder',
            label: 'Reorder Rig',
            connectionId: 'direct:env-reorder',
          },
          profile: {
            kind: 'DirectProfile',
            connectionId: 'direct:env-reorder',
            environmentId: 'env-reorder',
            label: 'Reorder Rig',
            httpBaseUrl: 'https://rig.example.com',
            wsBaseUrl: 'wss://rig.example.com',
            learned: false,
          },
        },
      ],
    })
    ;(registry as unknown as { notify: () => void }).notify()

    const reorderSpy = vi.spyOn(registry, 'reorderRoutes').mockRejectedValueOnce(new Error('reorder failed'))
    render(<KivioLinkEnvironmentsSection lang="en" />)

    fireEvent.click(screen.getByRole('button', { name: /device details for reorder rig/i }))
    const list = screen.getByRole('list', { name: 'Reorder Rig routes' })
    const initialOrder = Array.from(list.querySelectorAll('li')).map((li) => li.textContent)
    expect(initialOrder).toHaveLength(2)

    // Start dragging row 0 then cancel via dragEnd — dropping on row 1 afterwards must not trigger reorder
    const items = list.querySelectorAll('li')
    fireEvent.dragStart(items[0])
    fireEvent.dragEnd(items[0])
    fireEvent.drop(items[1])
    expect(reorderSpy).not.toHaveBeenCalled()

    // Click Move route up on the second route: reorder fails and optimistic order rolls back
    const moveUpButtons = screen.getAllByRole('button', { name: 'Move route up' })
    fireEvent.click(moveUpButtons[1])
    await waitFor(() => expect(reorderSpy).toHaveBeenCalledOnce())
    await waitFor(() => {
      const afterOrder = Array.from(list.querySelectorAll('li')).map((li) => li.textContent)
      expect(afterOrder).toEqual(initialOrder)
    })
  })

  it('shows hidden account devices with restore & unlink actions, handles host account mismatch + 409 recovery, and uses updated host toggle UX', async () => {
    stubDesktop()
    try {
      const mismatchedSnap = normalizeKivioLinkHostSnapshot({
        environmentId: 'env-local-mac',
        enabled: true,
        linked: true,
        linkedEmail: 'old-owner@example.org',
        cloudUserId: 'u-old',
        tunnelConnected: true,
        relayUrl: 'https://link.kivio-desktop.xyz',
        label: 'Local Mac',
        lastError: 'relay handshake failed\n  at stack frame line 2',
        pendingDevices: [],
        approvedDevices: [],
      })
      vi.spyOn(kivioLinkCloudApi, 'status').mockResolvedValue({ ok: true })
      vi.spyOn(kivioLinkCloudApi, 'listHostRequests').mockResolvedValue([])
      vi.spyOn(kivioLinkCloudApi, 'listEnvironments').mockResolvedValue([
        { environmentId: 'env-local-mac', label: 'Local Mac', status: 'online' },
        {
          environmentId: 'env-zmair',
          label: 'ZMair',
          status: 'online',
          descriptor: {
            environmentId: 'env-zmair',
            label: 'ZMair',
            serverVersion: '4.0.9',
            platform: { os: 'darwin', arch: 'arm64', machine: 'laptop' },
            capabilities: {},
          },
        },
      ])
      const unlinkCloudSpy = vi.spyOn(kivioLinkCloudApi, 'unlinkEnvironment').mockResolvedValue(undefined)
      vi.spyOn(hostKivioLinkApi, 'snapshot').mockResolvedValue(mismatchedSnap)
      vi.spyOn(hostKivioLinkApi, 'subscribeChanged').mockResolvedValue(() => {})
      const hostUpdateSpy = vi.spyOn(hostKivioLinkApi, 'update').mockImplementation(async (patch) => {
        if (patch.unlink) {
          return { ...mismatchedSnap, linked: false, cloudUserId: null, linkedEmail: null }
        }
        throw new Error('HTTP 409 account_mismatch')
      })
      vi.spyOn(desktopPreviewTunnelApi, 'list').mockResolvedValue([])

      const registry = getSharedEnvironmentRegistry()
      await registry.start()
      await registry.setCloudSession({
        user: { id: 'u-new', email: 'new-owner@example.org' },
        accessToken: 'tok-new',
      })
      await registry.removeEnvironment('env-zmair')

      render(<KivioLinkEnvironmentsSection lang="zh" />)

      // Count excludes PrimaryLocal and notes hidden device
      await waitFor(() => {
        expect(screen.getByText(/已发现 1 台其他设备 · 1 台已隐藏/)).toBeTruthy()
        expect(screen.getByText('已隐藏的同账号设备')).toBeTruthy()
        expect(screen.getByText('ZMair')).toBeTruthy()
        expect(screen.getByText('本机已绑定其他账号')).toBeTruthy()
        expect(screen.getByText('old-owner@example.org')).toBeTruthy()
        expect(screen.getByText('本机已在线 · 其他电脑或手机登录同一账号即可自动发现并连接')).toBeTruthy()
        expect(screen.getByText('本机连接提示：relay handshake failed')).toBeTruthy()
      })
      // Stack trace line 2 is stripped from inline status
      expect(screen.queryByText(/stack frame line 2/)).toBeNull()

      // Clicking "切换到当前账号" runs unlink + re-enroll and shows clear 409 actionable message
      hostUpdateSpy.mockClear()
      fireEvent.click(screen.getByRole('button', { name: '切换到当前账号' }))
      await waitFor(() => {
        expect(hostUpdateSpy).toHaveBeenNthCalledWith(1, { unlink: true, cloudToken: null })
        expect(hostUpdateSpy).toHaveBeenNthCalledWith(
          2,
          expect.objectContaining({ enabled: true, cloudToken: 'tok-new', cloudEmail: 'new-owner@example.org' }),
        )
        expect(screen.getByText(/本机仍绑定在原账号 old-owner@example\.org/)).toBeTruthy()
        expect(screen.getByText(/更新 Kivio Link 服务/)).toBeTruthy()
      })

      // Unlink hidden device calls cloud unlink API
      fireEvent.click(screen.getByRole('button', { name: '从账号解绑' }))
      await waitFor(() => {
        expect(unlinkCloudSpy).toHaveBeenCalledWith(
          expect.objectContaining({ environmentId: 'env-zmair', accessToken: 'tok-new' }),
        )
      })

      // Restore hidden device calls adoptRemovedCloudEnvironment
      const adoptSpy = vi.spyOn(registry, 'adoptRemovedCloudEnvironment').mockResolvedValue(undefined)
      fireEvent.click(screen.getByRole('button', { name: '恢复显示' }))
      await waitFor(() => {
        expect(adoptSpy).toHaveBeenCalledWith('env-zmair')
      })
    } finally {
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
    }
  })

  it('localizes environment_unlinked, supports device rename/reset, and shows approval-pending code without flicker', async () => {
    stubDesktop()
    try {
      const initialSnap = normalizeKivioLinkHostSnapshot({
        environmentId: 'env-local-mac',
        enabled: false,
        linked: false,
        tunnelConnected: false,
        relayUrl: 'https://link.kivio-desktop.xyz',
        label: 'Local Mac',
        customLabel: 'Studio Custom',
        lastError: 'environment_unlinked: revoked remotely',
        pendingDevices: [],
        approvedDevices: [],
      })
      vi.spyOn(kivioLinkCloudApi, 'status').mockResolvedValue({ ok: true })
      vi.spyOn(hostKivioLinkApi, 'snapshot').mockResolvedValue(initialSnap)
      vi.spyOn(hostKivioLinkApi, 'subscribeChanged').mockResolvedValue(() => {})
      const updateSpy = vi.spyOn(hostKivioLinkApi, 'update').mockImplementation(async (patch) => {
        if (patch.label === '') {
          return { ...initialSnap, label: 'OS-Host', config: { ...initialSnap.config, customLabel: null } }
        }
        return {
          ...initialSnap,
          label: patch.label ?? initialSnap.label,
          config: { ...initialSnap.config, customLabel: patch.label ?? null },
        }
      })
      vi.spyOn(desktopPreviewTunnelApi, 'list').mockResolvedValue([])

      const registry = getSharedEnvironmentRegistry()
      await registry.start()
      const entriesMap = (registry as unknown as { entries: Map<string, ConnectionCatalogEntry> }).entries
      entriesMap.set('env-laptop', {
        target: { kind: 'KivioLink', environmentId: 'env-laptop', label: 'MacBook Air' },
        profile: null,
        enabled: true,
        alwaysOn: false,
      })
      const statesMap = (registry as unknown as { states: Map<string, unknown> }).states
      // Even while phase === 'connecting' during 4s retry ticks, approval-pending stays visible!
      statesMap.set('env-laptop', {
        phase: 'connecting',
        desired: true,
        network: 'online',
        stage: 'authorizing',
        attempt: 3,
        generation: 1,
        lastFailure: {
          _tag: 'ConnectionTransientError',
          reason: 'approval-pending',
          verificationCode: 'K9P4-M2N7',
          detail: 'Approve this device',
        },
        retryAt: null,
        activeRouteId: null,
        refusedRouteIds: [],
        quietOffline: false,
      })
      ;(registry as unknown as { notify: () => void }).notify()

      render(<KivioLinkEnvironmentsSection lang="zh" />)

      await waitFor(() => {
        expect(screen.getByText(/本机在云端的绑定已失效，请重新关联账号/)).toBeTruthy()
        expect(screen.getByText('等待对端批准')).toBeTruthy()
        expect(screen.getByText('验证码 K9P4-M2N7')).toBeTruthy()
      })

      // Rename local device — Escape reverts draft cleanly
      const nameInput = screen.getByLabelText('本机名称') as HTMLInputElement
      expect(nameInput.value).toBe('Studio Custom')
      fireEvent.change(nameInput, { target: { value: 'Temp Draft' } })
      expect(nameInput.value).toBe('Temp Draft')
      fireEvent.keyDown(nameInput, { key: 'Escape' })
      expect(nameInput.value).toBe('Studio Custom')

      fireEvent.change(nameInput, { target: { value: 'Workstation Pro' } })
      fireEvent.click(screen.getByRole('button', { name: '保存' }))
      await waitFor(() => {
        expect(updateSpy).toHaveBeenCalledWith({ label: 'Workstation Pro' })
      })

      // Reset custom device name
      fireEvent.click(screen.getByRole('button', { name: '恢复默认' }))
      await waitFor(() => {
        expect(updateSpy).toHaveBeenCalledWith({ label: '' })
      })
    } finally {
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
    }
  })

  it('hides empty Advanced settings in Remote Web, gates Add device on secureContext, and offers 1-click relink when environment_unlinked', async () => {
    vi.stubGlobal('isSecureContext', false)
    render(<KivioLinkEnvironmentsSection lang="zh" />)
    expect(screen.queryByText('高级设置')).toBeNull()
    expect(screen.queryByRole('button', { name: '添加设备' })).toBeNull()
    cleanup()

    vi.stubGlobal('isSecureContext', true)
    stubDesktop()
    try {
      const unlinkedSnap = normalizeKivioLinkHostSnapshot({
        environmentId: 'env-local-mac',
        enabled: false,
        linked: false,
        tunnelConnected: false,
        relayUrl: 'https://link.kivio-desktop.xyz',
        label: 'Local Mac',
        lastError: 'environment_unlinked: revoked',
        pendingDevices: [],
        approvedDevices: [],
      })
      vi.spyOn(kivioLinkCloudApi, 'status').mockResolvedValue({ ok: true })
      vi.spyOn(kivioLinkCloudApi, 'listHostRequests').mockResolvedValue([])
      vi.spyOn(kivioLinkCloudApi, 'listEnvironments').mockResolvedValue([])
      vi.spyOn(hostKivioLinkApi, 'snapshot').mockResolvedValue(unlinkedSnap)
      vi.spyOn(hostKivioLinkApi, 'subscribeChanged').mockResolvedValue(() => {})
      const updateSpy = vi.spyOn(hostKivioLinkApi, 'update').mockResolvedValue({
        ...unlinkedSnap,
        linked: true,
        tunnelConnected: true,
        lastError: null,
        config: { ...unlinkedSnap.config, enabled: true },
      })
      vi.spyOn(desktopPreviewTunnelApi, 'list').mockResolvedValue([])

      const registry = getSharedEnvironmentRegistry()
      await registry.start()
      await registry.setCloudSession({
        user: { id: 'u-relink', email: 'relink@example.org' },
        accessToken: 'tok-relink',
      })
      updateSpy.mockClear()

      render(<KivioLinkEnvironmentsSection lang="zh" />)
      const relinkBtn = await screen.findByRole('button', { name: '重新关联本机' })
      expect(screen.getByText(/本机在云端的绑定已失效，请重新关联账号以恢复远程访问/)).toBeTruthy()
      fireEvent.click(relinkBtn)
      await waitFor(() => {
        expect(updateSpy).toHaveBeenCalledWith(
          expect.objectContaining({
            enabled: true,
            cloudToken: 'tok-relink',
            cloudEmail: 'relink@example.org',
          }),
        )
      })
    } finally {
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
    }
  })

  it('displays HTTPS badge for nearby LAN HTTPS devices and forwards tlsFingerprint from nearby selection or #pair=...&fp=... URL', async () => {
    stubDesktop()
    try {
      const fp = `sha256:${'f0e1d2c3'.repeat(8)}`
      vi.spyOn(hostKivioLinkApi, 'snapshot').mockRejectedValue(new Error('not started'))
      vi.spyOn(hostKivioLinkApi, 'subscribeChanged').mockResolvedValue(() => {})
      vi.spyOn(desktopPreviewTunnelApi, 'list').mockResolvedValue([])
      vi.spyOn(desktopDirectDiscoveryApi, 'discoverNearby').mockResolvedValue([
        {
          environmentId: 'env-lan-tls',
          label: 'Office Mac',
          source: 'lan',
          httpBaseUrl: 'https://192.168.1.50:3774',
          tlsFingerprint: fp,
          os: 'darwin',
          machine: 'laptop',
          version: '4.1.0',
        },
      ])

      const registry = getSharedEnvironmentRegistry()
      await registry.start()
      const pairSpy = vi.spyOn(registry, 'pairDirectEnvironment').mockResolvedValue({
        target: {
          kind: 'Direct',
          environmentId: 'env-lan-tls',
          label: 'Office Mac',
          connectionId: 'direct:env-lan-tls:https://192.168.1.50:3774',
        },
        profile: null,
        enabled: true,
      })

      render(<KivioLinkEnvironmentsSection lang="en" />)
      fireEvent.click(screen.getByRole('button', { name: 'Add device' }))

      await waitFor(() => {
        expect(screen.getByText('Office Mac')).toBeTruthy()
        expect(screen.getByText('HTTPS')).toBeTruthy()
      })

      // Selecting nearby device preserves its tlsFingerprint on submit
      fireEvent.click(screen.getByRole('button', { name: 'Use' }))
      fireEvent.change(screen.getByLabelText('One-time pairing code'), {
        target: { value: 'CODE-1234' },
      })
      fireEvent.click(screen.getByRole('button', { name: 'Verify & Connect' }))
      await waitFor(() => {
        expect(pairSpy).toHaveBeenCalledWith({
          httpBaseUrl: 'https://192.168.1.50:3774',
          pairingCode: 'CODE-1234',
          tlsFingerprint: fp,
        })
      })

      // Pasting a full #pair=...&fp=sha256:... link extracts tlsFingerprint directly
      pairSpy.mockClear()
      fireEvent.click(screen.getByRole('button', { name: 'Add device' }))
      fireEvent.change(screen.getByLabelText('Pairing URL or host address'), {
        target: { value: `https://192.168.1.99:3774/#pair=QR-9988&fp=${fp.toUpperCase()}` },
      })
      fireEvent.click(screen.getByRole('button', { name: 'Verify & Connect' }))
      await waitFor(() => {
        expect(pairSpy).toHaveBeenCalledWith({
          httpBaseUrl: 'https://192.168.1.99:3774/',
          pairingCode: 'QR-9988',
          tlsFingerprint: fp,
        })
      })
    } finally {
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
    }
  })
})
