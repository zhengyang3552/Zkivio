import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import {
  remoteWebCreatePairing,
  remoteWebResetMasterToken,
  remoteWebCopyMasterToken,
  remoteWebRevokeSession,
  remoteWebSnapshot,
  remoteWebUpdateConfig,
  subscribeRemoteWebChanged,
  type RemoteWebSnapshot,
} from '../../api/remoteWebContracts'
import { api } from '../../api/tauri'
import { confirmDialog } from '../../components/dialogQueue'
import { desktopDirectDiscoveryApi } from '../../api/environmentContracts'
import { RemoteAccessTab } from './RemoteAccessTab'

vi.mock('../../api/remoteWebContracts')
vi.mock('../../api/tauri', () => ({ api: { chatWriteClipboardText: vi.fn() } }))
vi.mock('../../components/dialogQueue')

const sample: RemoteWebSnapshot = {
  config: { enabled: true, autoStart: false, bindMode: 'loopback', port: 3773, sshHostHint: '' },
  running: true,
  boundAddr: '127.0.0.1:3773',
  lastError: null,
  activeWsCount: 2,
  masterTokenMasked: 'kv_****…cafe',
  sessions: [{
    sessionId: 'phone-1',
    deviceLabel: 'Phone',
    remoteAddr: '192.168.1.5',
    createdAt: 1735689600000,
    lastSeenAt: 1735776000000,
    expiresAt: 1738368000000,
    online: true,
  }],
  network: {
    username: 'dev', hostname: 'my-mac',
    lanIps: ['192.168.1.2'], tailscaleIps: ['100.64.0.2'],
    sshCommand: 'ssh -N -L 3773:127.0.0.1:3773 dev@my-mac',
    localUrl: 'http://127.0.0.1:3773',
    lanUrls: ['http://192.168.1.2:3773', 'http://100.64.0.2:3773'],
  },
}
const rawToken = 'kv_test_master_token_cafe'
let emitSnapshot: ((next: RemoteWebSnapshot) => void) | undefined
const unsubscribe = vi.fn()

beforeEach(() => {
  vi.resetAllMocks()
  emitSnapshot = undefined
  vi.mocked(remoteWebSnapshot).mockResolvedValue(sample)
  vi.mocked(remoteWebCopyMasterToken).mockResolvedValue(undefined)
  vi.mocked(subscribeRemoteWebChanged).mockImplementation(async handler => {
    emitSnapshot = handler
    return unsubscribe
  })
})

function showWebAccess(lang: 'zh' | 'en') {
  const view = render(<RemoteAccessTab lang={lang} />)
  fireEvent.click(screen.getByRole('tab', { name: lang === 'zh' ? '网页访问' : 'Web access' }))
  return view
}

describe('RemoteAccessTab', () => {
  it('opens Link independently and lets users return to it after a web service error', async () => {
    vi.mocked(remoteWebSnapshot).mockRejectedValue(new Error('offline'))
    render(<RemoteAccessTab lang="en" />)
    const link = screen.getByRole('tab', { name: 'Kivio Link', selected: true })
    expect(screen.getByRole('tabpanel')).toHaveAccessibleName('Kivio Link')
    expect(remoteWebSnapshot).not.toHaveBeenCalled()
    fireEvent.keyDown(link, { key: 'ArrowRight' })
    expect(screen.getByRole('tab', { name: 'Web access' })).toHaveFocus()
    await screen.findByRole('button', { name: /reload remote access/i })
    fireEvent.click(link)
    expect(screen.getByRole('tabpanel')).toHaveAccessibleName('Kivio Link')
  })

  it('keeps the pairing and web drafts while switching panels', async () => {
    render(<RemoteAccessTab lang="en" />)
    fireEvent.click(screen.getByRole('button', { name: 'Add device' }))
    const address = 'https://dev.example'
    fireEvent.change(screen.getByLabelText('Pairing URL or host address'), { target: { value: address } })
    const web = screen.getByRole('tab', { name: 'Web access' })
    fireEvent.click(web)
    fireEvent.change(await screen.findByRole('spinbutton', { name: 'Port' }), { target: { value: '4773' } })
    fireEvent.click(screen.getByRole('tab', { name: 'Kivio Link' }))
    expect(screen.getByLabelText('Pairing URL or host address')).toHaveValue(address)
    fireEvent.click(web)
    expect(screen.getByRole('spinbutton', { name: 'Port' })).toHaveValue(4773)
    expect(remoteWebSnapshot).toHaveBeenCalledTimes(1)
  })

  it('shows the running service, access details, masked token, and device metadata', async () => {
    showWebAccess('en')

    expect(await screen.findByText('Running')).toBeInTheDocument()
    expect(screen.getByText(sample.boundAddr ?? '')).toBeInTheDocument()
    expect(screen.getByText('2 WebSocket connections')).toBeInTheDocument()
    expect(screen.getByText(sample.network.sshCommand)).toBeInTheDocument()
    expect(screen.getByText(sample.network.localUrl)).toBeInTheDocument()
    expect(screen.getByText(sample.network.lanUrls[1])).toBeInTheDocument()
    expect(screen.getByText(sample.masterTokenMasked)).toBeInTheDocument()
    expect(screen.queryByText(rawToken)).not.toBeInTheDocument()
    expect(remoteWebCopyMasterToken).not.toHaveBeenCalled()
    expect(screen.getByText('Phone')).toBeInTheDocument()
    expect(screen.getByText('Online')).toBeInTheDocument()
    expect(screen.getByText(/192\.168\.1\.5 · Last active .+ · Expires .+/)).toBeInTheDocument()
  })

  it('applies service and auto-start switches, the binding, and a valid port', async () => {
    const user = userEvent.setup()
    const stopped = { ...sample, config: { ...sample.config, enabled: false }, running: false, boundAddr: null }
    const autoStarted = { ...stopped, config: { ...stopped.config, autoStart: true } }
    const lan = { ...autoStarted, config: { ...autoStarted.config, bindMode: 'lan' as const } }
    const moved = { ...lan, config: { ...lan.config, port: 4800 }, network: { ...lan.network, localUrl: 'http://127.0.0.1:4800' } }
    vi.mocked(remoteWebUpdateConfig)
      .mockResolvedValueOnce(stopped).mockResolvedValueOnce(autoStarted)
      .mockResolvedValueOnce(lan).mockResolvedValueOnce(moved)

    showWebAccess('en')
    const enable = await screen.findByRole('switch', { name: 'Enable Remote Web Service' })
    await user.click(enable)
    expect(remoteWebUpdateConfig).toHaveBeenNthCalledWith(1, stopped.config)
    expect(await screen.findByText('Stopped')).toBeInTheDocument()
    expect(enable).not.toBeChecked()

    const autoStart = screen.getByRole('switch', { name: 'Auto-start on app launch' })
    await user.click(autoStart)
    expect(remoteWebUpdateConfig).toHaveBeenNthCalledWith(2, autoStarted.config)
    expect(autoStart).toBeChecked()

    const bindMode = screen.getByRole('button', { name: 'Bind mode' })
    await user.click(bindMode)
    await user.click(screen.getByRole('option', { name: 'LAN / Tailscale' }))
    expect(remoteWebUpdateConfig).toHaveBeenNthCalledWith(3, lan.config)
    expect(bindMode).toHaveTextContent('LAN / Tailscale')

    const port = screen.getByRole('spinbutton', { name: 'Port' })
    const apply = screen.getByRole('button', { name: 'Apply port' })
    await user.clear(port)
    await user.type(port, '1000')
    expect(screen.getByRole('alert')).toHaveTextContent('Enter a whole number from 1024 to 65535.')
    expect(apply).toBeDisabled()
    expect(remoteWebUpdateConfig).toHaveBeenCalledTimes(3)

    await user.clear(port)
    await user.type(port, '4800')
    await user.click(apply)
    expect(remoteWebUpdateConfig).toHaveBeenNthCalledWith(4, moved.config)
    expect(await screen.findByText(moved.network.localUrl)).toBeInTheDocument()
    expect(apply).toBeDisabled()
  })

  it('saves the SSH host hint and copies the command returned by the backend', async () => {
    const user = userEvent.setup()
    const config = { ...sample.config, sshHostHint: 'dev@100.64.0.2' }
    const sshCommand = 'ssh -N -L 3773:127.0.0.1:3773 dev@100.64.0.2'
    vi.mocked(remoteWebUpdateConfig).mockResolvedValue({ ...sample, config, network: { ...sample.network, sshCommand } })
    showWebAccess('en')

    await user.type(await screen.findByRole('textbox', { name: 'SSH host hint (optional)' }), config.sshHostHint)
    await user.click(screen.getByRole('button', { name: 'Save host' }))
    expect(remoteWebUpdateConfig).toHaveBeenCalledWith(config)
    expect(await screen.findByText(sshCommand)).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Copy command' }))
    expect(api.chatWriteClipboardText).toHaveBeenCalledWith(sshCommand)
  })

  it('uses a trusted mobile HTTPS address without enabling LAN or reusing another QR', async () => {
    const user = userEvent.setup()
    const address = 'https://host.example/kivio'
    vi.mocked(remoteWebCreatePairing).mockResolvedValue({
      code: 'one-time', pairingUrl: `${address}/#pair=one-time`, qrSvg: '<svg/>', expiresAt: Date.now() + 300_000,
    })
    showWebAccess('en')
    await user.click(await screen.findByRole('button', { name: 'Pairing address' }))
    await user.click(screen.getByRole('option', { name: 'Kivio Mobile · HTTPS' }))
    const input = screen.getByLabelText('Mobile HTTPS address')
    const generate = screen.getByRole('button', { name: 'Generate Pairing QR (5 min)' })
    for (const value of ['', 'http://host.example', 'https://u:p@host.example', 'https://127.0.0.1', address + '?token=bad', address + '/#pair=bad']) {
      fireEvent.change(input, { target: { value } })
      expect(generate).toBeDisabled()
    }
    fireEvent.change(input, { target: { value: address + '/' } })
    await user.click(generate)
    expect(remoteWebCreatePairing).toHaveBeenCalledWith(address)
    expect(remoteWebUpdateConfig).not.toHaveBeenCalled()
    await screen.findByRole('img', { name: 'Pairing QR code' })
    fireEvent.change(input, { target: { value: 'https://other.example' } })
    expect(screen.queryByRole('img', { name: 'Pairing QR code' })).not.toBeInTheDocument()
  })

  it('generates a pairing for the selected address and isolates the SVG in an image', async () => {
    const user = userEvent.setup()
    vi.mocked(remoteWebSnapshot).mockResolvedValue({ ...sample, config: { ...sample.config, bindMode: 'lan' } })
    const url = sample.network.lanUrls[1]
    const pairingUrl = `${url}/#pair=test-code`
    const qrSvg = '<svg xmlns="http://www.w3.org/2000/svg"><script>bad()</script></svg>'
    const expiresAt = Date.now() + 300_000
    vi.mocked(remoteWebCreatePairing).mockResolvedValue({ code: 'test-code', pairingUrl, qrSvg, expiresAt })

    const { container } = showWebAccess('en')
    await user.click(await screen.findByRole('button', { name: 'Pairing address' }))
    await user.click(screen.getByRole('option', { name: url }))
    await user.click(screen.getByRole('button', { name: 'Generate Pairing QR (5 min)' }))

    expect(remoteWebCreatePairing).toHaveBeenCalledWith(url)
    const qr = await screen.findByRole('img', { name: 'Pairing QR code' })
    expect(qr).toHaveAttribute('src', `data:image/svg+xml,${encodeURIComponent(qrSvg)}`)
    expect(container.querySelector('script')).toBeNull()
    expect(screen.getByText('test-code')).toBeInTheDocument()
    expect(screen.getByText(/Expires at/).querySelector('time')).toHaveAttribute('datetime', new Date(expiresAt).toISOString())
    expect(screen.getByText(pairingUrl)).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Copy Pairing Link' }))
    expect(api.chatWriteClipboardText).toHaveBeenCalledWith(pairingUrl)
  })

  it('asks the desktop to copy the token on demand without passing the secret through the renderer', async () => {
    const user = userEvent.setup()
    showWebAccess('en')

    await user.click(await screen.findByRole('button', { name: 'Copy Token' }))
    expect(remoteWebCopyMasterToken).toHaveBeenCalledOnce()
    expect(api.chatWriteClipboardText).not.toHaveBeenCalled()
    expect(screen.getByText(sample.masterTokenMasked)).toBeInTheDocument()
    expect(screen.queryByText(rawToken)).not.toBeInTheDocument()
  })

  it('revokes a device and reflects the returned sessions', async () => {
    const user = userEvent.setup()
    vi.mocked(remoteWebRevokeSession).mockResolvedValue({ ...sample, sessions: [] })
    showWebAccess('en')

    await user.click(await screen.findByRole('button', { name: 'Revoke Phone' }))
    expect(remoteWebRevokeSession).toHaveBeenCalledWith('phone-1')
    expect(await screen.findByText('No devices have paired yet.')).toBeInTheDocument()
  })

  it('resets the token only after confirmation and refreshes the masked token and devices', async () => {
    const user = userEvent.setup()
    vi.mocked(confirmDialog).mockResolvedValueOnce(false).mockResolvedValueOnce(true)
    vi.mocked(remoteWebResetMasterToken).mockResolvedValue({ ...sample, masterTokenMasked: 'kv_****…abcd', sessions: [] })
    showWebAccess('en')

    const reset = await screen.findByRole('button', { name: 'Reset Token & Sign Out All' })
    await user.click(reset)
    expect(confirmDialog).toHaveBeenCalledWith(expect.objectContaining({ danger: true }))
    expect(remoteWebResetMasterToken).not.toHaveBeenCalled()
    await user.click(reset)
    expect(remoteWebResetMasterToken).toHaveBeenCalledOnce()
    expect(await screen.findByText('kv_****…abcd')).toBeInTheDocument()
    expect(screen.getByText('No devices have paired yet.')).toBeInTheDocument()
  })

  it('uses live events even while the initial read is pending, keeps port edits, and unsubscribes', async () => {
    const user = userEvent.setup()
    let completeInitialRead: (value: RemoteWebSnapshot) => void = () => {}
    vi.mocked(remoteWebSnapshot).mockReturnValue(new Promise(resolve => { completeInitialRead = resolve }))
    const { unmount } = showWebAccess('zh')

    await waitFor(() => expect(remoteWebSnapshot).toHaveBeenCalledOnce())
    act(() => emitSnapshot?.({ ...sample, activeWsCount: 3 }))
    expect(screen.getByText('3 个 WebSocket 连接')).toBeInTheDocument()
    await act(async () => completeInitialRead(sample))
    expect(screen.getByText('3 个 WebSocket 连接')).toBeInTheDocument()

    const port = screen.getByRole('spinbutton', { name: '端口' })
    await user.clear(port)
    await user.type(port, '4800')
    act(() => emitSnapshot?.({ ...sample, running: false, boundAddr: null, lastError: 'Port is already in use' }))
    expect(screen.getByText('已停止')).toBeInTheDocument()
    expect(screen.getByRole('alert')).toHaveTextContent('Port is already in use')
    expect(port).toHaveValue(4800)
    unmount()
    expect(unsubscribe).toHaveBeenCalledOnce()
  })

  it('shows a cleartext HTTP and settings access warning only when LAN bind mode is selected', async () => {
    const { rerender } = showWebAccess('en')
    await screen.findByText('Running')
    expect(screen.queryByText(/plaintext HTTP/i)).not.toBeInTheDocument()

    act(() => emitSnapshot?.({ ...sample, config: { ...sample.config, bindMode: 'lan' } }))
    const note = screen.getByRole('note')
    expect(note).toHaveTextContent(/0\.0\.0\.0 serves plaintext HTTP/i)
    expect(note).toHaveTextContent(/Tailscale/i)

    rerender(<RemoteAccessTab lang="zh" />)
    expect(screen.getByRole('note')).toHaveTextContent(/0\.0\.0\.0 会以明文 HTTP/)
  })

  it('enables Tailscale HTTPS serve in one click and exposes the verified https://*.ts.net address for pairing QR', async () => {
    const user = userEvent.setup()
    const statusSpy = vi
      .spyOn(desktopDirectDiscoveryApi, 'tailscaleStatus')
      .mockResolvedValue({
        installed: true,
        running: true,
        backendState: 'Running',
        selfDnsName: 'zmair-mac.tail1234.ts.net',
        tailscaleIps: ['100.64.0.10'],
        httpsUrl: null,
        serveActive: false,
        serveCommand: 'tailscale serve --bg http://127.0.0.1:3773',
      })
    const serveSpy = vi
      .spyOn(desktopDirectDiscoveryApi, 'setTailscaleServe')
      .mockResolvedValue({
        installed: true,
        running: true,
        backendState: 'Running',
        selfDnsName: 'zmair-mac.tail1234.ts.net',
        tailscaleIps: ['100.64.0.10'],
        httpsUrl: 'https://zmair-mac.tail1234.ts.net',
        serveActive: true,
        serveCommand: 'tailscale serve --bg http://127.0.0.1:3773',
      })
    vi.mocked(remoteWebCreatePairing).mockResolvedValue({
      code: 'TS-9999',
      expiresAt: Date.now() + 300_000,
      pairingUrl: 'https://zmair-mac.tail1234.ts.net/#pair=TS-9999',
      qrSvg: '<svg></svg>',
    })

    try {
      showWebAccess('en')
      expect(await screen.findByText('Online · HTTPS off')).toBeInTheDocument()
      await user.click(screen.getByRole('button', { name: 'Enable Tailscale HTTPS' }))
      expect(serveSpy).toHaveBeenCalledWith(true)
      expect(await screen.findByText('HTTPS ready')).toBeInTheDocument()

      await user.click(screen.getByRole('button', { name: /Generate Pairing QR/i }))
      expect(remoteWebCreatePairing).toHaveBeenCalledWith('https://zmair-mac.tail1234.ts.net')
    } finally {
      statusSpy.mockRestore()
      serveSpy.mockRestore()
    }
  })

  it('defaults pairing QR address to Tailscale HTTPS on load when available unless manually overridden', async () => {
    const user = userEvent.setup()
    const statusSpy = vi
      .spyOn(desktopDirectDiscoveryApi, 'tailscaleStatus')
      .mockResolvedValue({
        installed: true,
        running: true,
        backendState: 'Running',
        selfDnsName: 'studio.tail9999.ts.net',
        tailscaleIps: ['100.64.0.22'],
        httpsUrl: 'https://studio.tail9999.ts.net',
        serveActive: true,
        serveCommand: 'tailscale serve --bg http://127.0.0.1:3773',
      })
    vi.mocked(remoteWebCreatePairing).mockResolvedValue({
      code: 'TS-AUTO',
      expiresAt: Date.now() + 300_000,
      pairingUrl: 'https://studio.tail9999.ts.net/#pair=TS-AUTO',
      qrSvg: '<svg></svg>',
    })

    try {
      showWebAccess('en')
      expect(await screen.findByText('HTTPS ready')).toBeInTheDocument()
      await user.click(screen.getByRole('button', { name: /Generate Pairing QR/i }))
      expect(remoteWebCreatePairing).toHaveBeenCalledWith('https://studio.tail9999.ts.net')

      // Manual selection overrides the Tailscale default
      await user.click(screen.getByRole('button', { name: 'Pairing address' }))
      await user.click(screen.getByRole('option', { name: 'Browser · Automatic address' }))
      await user.click(screen.getByRole('button', { name: /Generate Pairing QR/i }))
      expect(remoteWebCreatePairing).toHaveBeenLastCalledWith(undefined)
    } finally {
      statusSpy.mockRestore()
    }
  })

  it('defaults pairing QR address to LAN HTTPS when Tailscale HTTPS is absent and lists LAN HTTPS in the selector', async () => {
    const user = userEvent.setup()
    const lanTlsUrl = 'https://192.168.1.2:3774'
    const fp = `sha256:${'abcd1234'.repeat(8)}`
    vi.mocked(remoteWebSnapshot).mockResolvedValue({
      ...sample,
      network: {
        ...sample.network,
        lanTlsUrls: [lanTlsUrl],
        tlsFingerprint: fp,
      },
    })
    vi.mocked(remoteWebCreatePairing).mockResolvedValue({
      code: 'LAN-TLS-1',
      expiresAt: Date.now() + 300_000,
      pairingUrl: `${lanTlsUrl}/#pair=LAN-TLS-1&fp=${fp}`,
      qrSvg: '<svg></svg>',
    })

    showWebAccess('en')
    const pairingSelect = await screen.findByRole('button', { name: 'Pairing address' })
    expect(pairingSelect).toHaveTextContent(`LAN HTTPS (Mobile & Desktop) · ${lanTlsUrl}`)

    await user.click(screen.getByRole('button', { name: /Generate Pairing QR/i }))
    expect(remoteWebCreatePairing).toHaveBeenCalledWith(lanTlsUrl)
  })
})
