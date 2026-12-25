import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { RemoteWebGate } from '../../RemoteWebGate'
import {
  DEFAULT_KIVIO_LINK_PUBLIC_URL,
  kivioLinkCloudApi,
  KivioLinkHttpError,
  type KivioLinkDeviceTokenPollResult,
} from '../../api/environmentContracts'
import {
  getSharedEnvironmentRegistry,
  resetSharedEnvironmentRegistryForTest,
} from '../../environment-runtime/public/index'
import { KivioLinkSignIn } from './KivioLinkSignIn'

const grant = {
  deviceCode: 'private-device-secret', userCode: 'ABCD-EFGH',
  verificationUri: 'https://unused.example/device', verificationUriComplete: 'https://unused.example/device?user_code=ignored',
  interval: 0, expiresIn: 600,
}
const user = { id: 'u-test', email: 'person@example.org' }
const approval = { status: 'approved', accessToken: 'private-session', tokenType: 'Bearer', expiresIn: 3600 } as const
const button = (name: RegExp) => screen.getByRole('button', { name })

async function showGate() {
  render(<RemoteWebGate onAuthenticated={vi.fn()}><div>Workbench</div></RemoteWebGate>)
  fireEvent.click(await screen.findByRole('button', { name: /Kivio Link account/ }))
}

function showForm() {
  const onSignedIn = vi.fn()
  render(<KivioLinkSignIn zh={false} initialRelayUrl={DEFAULT_KIVIO_LINK_PUBLIC_URL} onSignedIn={onSignedIn} />)
  return onSignedIn
}

describe('Kivio Link sign-in in the browser', () => {
  beforeEach(() => {
    localStorage.clear()
    resetSharedEnvironmentRegistryForTest()
    vi.stubGlobal('isSecureContext', true)
    vi.stubGlobal('fetch', vi.fn(async (url: string) => {
      if (String(url).endsWith('/health')) return Response.json({ ok: true })
      if (String(url).endsWith('/auth/me')) return new Response(null, { status: 401 })
      throw new Error('Unexpected request')
    }))
    vi.spyOn(window, 'open').mockReturnValue(null)
    vi.spyOn(kivioLinkCloudApi, 'status').mockResolvedValue({
      ok: true, passwordAuthEnabled: false,
      oauthProviders: [{ id: 'google', enabled: false }, { id: 'github', enabled: true }],
    })
    vi.spyOn(kivioLinkCloudApi, 'startDeviceAuth').mockResolvedValue(grant)
    vi.spyOn(kivioLinkCloudApi, 'pollDeviceToken').mockResolvedValue(approval)
    vi.spyOn(kivioLinkCloudApi, 'me').mockResolvedValue(user)
    vi.spyOn(kivioLinkCloudApi, 'listEnvironments').mockResolvedValue([])
  })

  afterEach(() => {
    cleanup()
    resetSharedEnvironmentRegistryForTest()
    vi.useRealTimers()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
    localStorage.clear()
  })

  it('opens the configured provider, saves one session and offers a way out of an empty device list', async () => {
    const registry = getSharedEnvironmentRegistry()
    const save = vi.spyOn(registry, 'setCloudSession')
    await showGate()
    await waitFor(() => expect((button(/Continue with Google/) as HTMLButtonElement).disabled).toBe(true))
    expect(screen.queryByLabelText('Password')).toBeNull()
    fireEvent.click(button(/Continue with GitHub/))
    await screen.findByText(grant.userCode)
    // A browser can block the first async popup. The retry runs in a click handler.
    fireEvent.click(button(/Open sign-in page/))
    expect(window.open).toHaveBeenCalledTimes(2)
    expect(window.open).toHaveBeenCalledWith(
      DEFAULT_KIVIO_LINK_PUBLIC_URL + '/api/v1/auth/github/start?user_code=' + grant.userCode,
      '_blank', 'noopener,noreferrer',
    )
    expect(document.body.innerHTML).not.toContain(grant.deviceCode)
    await screen.findByText(/No devices are linked/)
    expect(document.body.innerHTML).not.toContain(approval.accessToken)
    expect(save).toHaveBeenCalledTimes(1)
    expect(registry.getSnapshot().cloudUser).toEqual(user)
    fireEvent.click(button(/Refresh devices/))
    await waitFor(() => expect(kivioLinkCloudApi.listEnvironments).toHaveBeenCalledTimes(2))
    fireEvent.click(button(/Sign out of Kivio Link/))
    await screen.findByRole('button', { name: /Continue with GitHub/ })
    expect(registry.getSnapshot().cloudUser).toBeNull()
  })

  it('restores a signed-in account with no hosts without requesting a second grant', async () => {
    const registry = getSharedEnvironmentRegistry()
    await registry.start()
    await registry.setCloudSession({ user, accessToken: approval.accessToken })
    render(<RemoteWebGate onAuthenticated={vi.fn()}><div>Workbench</div></RemoteWebGate>)
    await screen.findByText(/No devices are linked/)
    expect(button(/Refresh devices/)).toBeTruthy()
    expect(button(/Sign out of Kivio Link/)).toBeTruthy()
    expect(kivioLinkCloudApi.startDeviceAuth).not.toHaveBeenCalled()
  })

  it('cancels a pending device grant before the browser is opened', async () => {
    let finish!: (result: typeof grant) => void
    vi.mocked(kivioLinkCloudApi.startDeviceAuth).mockImplementation(() => new Promise(resolve => { finish = resolve }))
    await showGate()
    fireEvent.click(button(/Continue with GitHub/))
    const signal = vi.mocked(kivioLinkCloudApi.startDeviceAuth).mock.calls[0][1]
    fireEvent.click(button(/Direct token/))
    expect(signal?.aborted).toBe(true)
    await act(async () => finish(grant))
    expect(window.open).not.toHaveBeenCalled()
    expect(kivioLinkCloudApi.pollDeviceToken).not.toHaveBeenCalled()
  })

  it('drops a late approval after a user switches back to direct pairing', async () => {
    let finish!: (outcome: KivioLinkDeviceTokenPollResult) => void
    vi.mocked(kivioLinkCloudApi.pollDeviceToken).mockImplementation(() => new Promise(resolve => { finish = resolve }))
    await showGate()
    fireEvent.click(button(/Continue with GitHub/))
    await waitFor(() => expect(kivioLinkCloudApi.pollDeviceToken).toHaveBeenCalledOnce())
    const signal = vi.mocked(kivioLinkCloudApi.pollDeviceToken).mock.calls[0][1]
    fireEvent.click(button(/Direct token/))
    expect(signal?.aborted).toBe(true)
    await act(async () => finish(approval))
    expect(kivioLinkCloudApi.me).not.toHaveBeenCalled()
    expect(getSharedEnvironmentRegistry().getSnapshot().cloudUser).toBeNull()
  })

  it('observes slow_down and expires the user code before the next poll', async () => {
    vi.useFakeTimers()
    vi.mocked(kivioLinkCloudApi.startDeviceAuth).mockResolvedValue({ ...grant, interval: 1, expiresIn: 4 })
    vi.mocked(kivioLinkCloudApi.pollDeviceToken).mockResolvedValue({ status: 'pending', slowDown: true })
    const signedIn = showForm()
    await act(async () => { fireEvent.click(button(/Continue with GitHub/)) })
    await act(async () => { await vi.advanceTimersByTimeAsync(1000) })
    expect(kivioLinkCloudApi.pollDeviceToken).toHaveBeenCalledTimes(1)
    await act(async () => { await vi.advanceTimersByTimeAsync(3000) })
    expect(screen.getByRole('alert').textContent).toMatch(/expired/i)
    expect(screen.queryByText(grant.userCode)).toBeNull()
    expect(kivioLinkCloudApi.pollDeviceToken).toHaveBeenCalledTimes(1)
    expect(signedIn).not.toHaveBeenCalled()
  })

  it('only offers password login after the selected relay opts in, and forgets the password on relay change', async () => {
    const relay = 'https://self.example/kivio'
    vi.mocked(kivioLinkCloudApi.status).mockImplementation(async url => ({
      ok: true, passwordAuthEnabled: url === relay, oauthProviders: [],
    }))
    const login = vi.spyOn(kivioLinkCloudApi, 'login').mockResolvedValue({ user, accessToken: 'test-token' })
    const signedIn = showForm()
    const url = screen.getByLabelText('Kivio Link server URL')
    expect(screen.queryByLabelText('Password')).toBeNull()
    fireEvent.change(url, { target: { value: relay } })
    fireEvent.change(await screen.findByLabelText('Password'), { target: { value: 'unused-test-secret' } })
    fireEvent.change(url, { target: { value: relay + '/' } })
    expect(screen.getByLabelText('Password')).toBeTruthy()
    fireEvent.change(url, { target: { value: DEFAULT_KIVIO_LINK_PUBLIC_URL } })
    expect(screen.queryByLabelText('Password')).toBeNull()
    fireEvent.change(url, { target: { value: relay } })
    const password = await screen.findByLabelText('Password') as HTMLInputElement
    expect(password.value).toBe('')
    fireEvent.change(password, { target: { value: 'fixture' } })
    fireEvent.change(screen.getByLabelText('Email'), { target: { value: user.email } })
    fireEvent.click(button(/Sign in with password/))
    await waitFor(() => expect(signedIn).toHaveBeenCalledOnce())
    expect(login).toHaveBeenCalledWith({ relayUrl: relay, email: user.email, password: 'fixture' }, expect.any(AbortSignal))
    expect(getSharedEnvironmentRegistry().getSnapshot().cloudRelayUrl).toBe(relay)
  })

  it('does not request credentials or start a cloud grant on insecure LAN pages', () => {
    vi.stubGlobal('isSecureContext', false)
    showForm()
    expect(screen.getByRole('alert').textContent).toContain('HTTPS')
    expect(kivioLinkCloudApi.status).not.toHaveBeenCalled()
    expect(kivioLinkCloudApi.startDeviceAuth).not.toHaveBeenCalled()
    expect(screen.queryByLabelText('Password')).toBeNull()
  })

  it('survives transient network errors and HTTP 429 during device polling, and localizes password auth errors', async () => {
    vi.mocked(kivioLinkCloudApi.pollDeviceToken)
      .mockRejectedValueOnce(new TypeError('Failed to fetch'))
      .mockRejectedValueOnce(
        new KivioLinkHttpError({
          status: 429,
          code: 'auth_rate_limited',
          retryAfterSeconds: 0.01,
          message: 'Too many requests',
        }),
      )
      .mockResolvedValueOnce(approval)

    const signedIn = showForm()
    fireEvent.click(button(/Continue with GitHub/))
    await waitFor(() => expect(signedIn).toHaveBeenCalledOnce())
    expect(kivioLinkCloudApi.pollDeviceToken).toHaveBeenCalledTimes(3)

    // Localized password auth errors: reason checked BEFORE generic code (auth_invalid + invalid_credentials, email_already_registered)
    cleanup()
    vi.mocked(kivioLinkCloudApi.status).mockResolvedValue({
      ok: true,
      passwordAuthEnabled: true,
      oauthProviders: [],
    })
    const registry = getSharedEnvironmentRegistry()
    vi.spyOn(registry, 'signInKivioLink')
      .mockRejectedValueOnce(
        new KivioLinkHttpError({
          status: 401,
          code: 'auth_invalid',
          reason: 'invalid_credentials',
          message: 'bad',
        }),
      )
      .mockRejectedValueOnce(
        new KivioLinkHttpError({
          status: 409,
          code: 'email_already_registered',
          message: 'dup',
        }),
      )
    render(<KivioLinkSignIn zh={true} initialRelayUrl={DEFAULT_KIVIO_LINK_PUBLIC_URL} onSignedIn={vi.fn()} />)
    fireEvent.change(await screen.findByLabelText('邮箱'), { target: { value: 'a@b.c' } })
    fireEvent.change(screen.getByLabelText('密码'), { target: { value: 'wrong' } })
    fireEvent.click(screen.getByRole('button', { name: '使用密码登录' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('邮箱或密码错误')

    fireEvent.click(screen.getByRole('button', { name: '使用密码登录' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('该邮箱已注册')
  })
})
