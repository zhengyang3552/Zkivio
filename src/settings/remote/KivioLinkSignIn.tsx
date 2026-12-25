import { useEffect, useRef, useState, type FormEvent } from 'react'
import { Check, Copy, ExternalLink, Settings2 } from 'lucide-react'
import {
  buildKivioLinkOAuthStartUrl,
  DEFAULT_KIVIO_LINK_PUBLIC_URL,
  kivioLinkCloudApi,
  KivioLinkHttpError,
  safeIsTauriRuntime,
  type KivioLinkDeviceTokenPollResult,
  type KivioLinkOAuthProviderId,
  type KivioLinkRelayStatus,
} from '../../api/environmentContracts'
import { api } from '../../api/tauri'
import { Button, IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import { getSharedEnvironmentRegistry } from '../../environment-runtime/public/index'
import { Input } from '../public/controls'

function GoogleMarkIcon() {
  return (
    <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
      <path d="M21.35 11.1H12v2.98h5.36c-.24 1.38-1.02 2.55-2.19 3.33v2.77h3.55c2.08-1.91 3.28-4.73 3.28-8.1 0-.65-.06-1.32-.19-1.98zM12 22c2.97 0 5.46-.98 7.28-2.66l-3.55-2.77c-.98.66-2.24 1.06-3.73 1.06-2.87 0-5.3-1.94-6.17-4.54H2.18v2.85A9.996 9.996 0 0 0 12 22zm-6.17-8.91A6.01 6.01 0 0 1 5.51 11c0-.69.12-1.36.32-1.99V6.16H2.18A9.996 9.996 0 0 0 1 11c0 1.61.39 3.14 1.18 4.49l3.65-2.4zM12 4.98c1.62 0 3.07.56 4.21 1.65l3.15-3.15C17.45 1.69 14.97.6 12 .6 7.7.6 3.98 3.07 2.18 6.66l3.65 2.85C6.7 6.91 9.13 4.98 12 4.98z" />
    </svg>
  )
}

function GitHubMarkIcon() {
  return (
    <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
      <path d="M12 .5A11.5 11.5 0 0 0 .5 12.3c0 5.22 3.29 9.64 7.86 11.2.58.11.79-.26.79-.57v-2.02c-3.2.71-3.88-1.58-3.88-1.58-.52-1.36-1.28-1.72-1.28-1.72-1.05-.73.08-.72.08-.72 1.16.08 1.77 1.22 1.77 1.22 1.03 1.81 2.7 1.29 3.36.98.1-.76.4-1.29.73-1.59-2.56-.3-5.25-1.31-5.25-5.84 0-1.29.45-2.34 1.19-3.17-.12-.3-.52-1.51.11-3.15 0 0 .97-.32 3.18 1.21a10.8 10.8 0 0 1 5.8 0c2.2-1.53 3.17-1.21 3.17-1.21.63 1.64.23 2.85.11 3.15.74.83 1.19 1.88 1.19 3.17 0 4.54-2.7 5.54-5.27 5.83.41.37.78 1.09.78 2.2v3.26c0 .31.21.68.8.57A11.52 11.52 0 0 0 23.5 12.3 11.5 11.5 0 0 0 12 .5z" />
    </svg>
  )
}

async function openSystemBrowserUrl(url: string): Promise<void> {
  if (safeIsTauriRuntime()) {
    await api.openExternal(url)
    return
  }
  if (typeof window !== 'undefined' && typeof window.open === 'function') {
    window.open(url, '_blank', 'noopener,noreferrer')
  }
}

async function copyTextToClipboard(text: string): Promise<void> {
  if (safeIsTauriRuntime()) {
    await api.chatWriteClipboardText(text)
    return
  }
  if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
    await navigator.clipboard.writeText(text)
    return
  }
  await api.chatWriteClipboardText(text)
}

interface DevicePrompt {
  provider: KivioLinkOAuthProviderId
  userCode: string
  launchUrl: string
}

function delay(ms: number, signal: AbortSignal) {
  return new Promise<void>((resolve) => {
    const finish = () => {
      clearTimeout(timer)
      signal.removeEventListener('abort', finish)
      resolve()
    }
    const timer = setTimeout(finish, ms)
    signal.addEventListener('abort', finish, { once: true })
  })
}

function validRelayUrl(value: string) {
  try {
    const url = new URL(value)
    return (url.protocol === 'https:' || (url.protocol === 'http:' && ['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname)))
      && !url.username && !url.password && !url.search && !url.hash
  } catch {
    return false
  }
}

export function KivioLinkSignIn({
  zh, initialRelayUrl, disabled = false, onSignedIn,
}: {
  zh: boolean
  initialRelayUrl: string
  disabled?: boolean
  onSignedIn?: () => void
}) {
  const registry = getSharedEnvironmentRegistry()
  const [relayUrlDraft, setRelayUrlDraft] = useState(initialRelayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL)
  const relayUrl = (relayUrlDraft.trim() || DEFAULT_KIVIO_LINK_PUBLIC_URL).replace(/\/+$/, '')
  const [editingServer, setEditingServer] = useState(relayUrl !== DEFAULT_KIVIO_LINK_PUBLIC_URL)
  const [discovery, setDiscovery] = useState<{ relayUrl: string; status: KivioLinkRelayStatus }>()
  const [pendingDeviceAuth, setPendingDeviceAuth] = useState<DevicePrompt | null>(null)
  const [copiedDeviceLink, setCopiedDeviceLink] = useState(false)
  const [error, setError] = useState('')
  const [email, setEmail] = useState('')
  const [password, setPassword] = useState('')
  const [working, setWorking] = useState(false)
  const request = useRef<AbortController | null>(null)
  const isDesktop = safeIsTauriRuntime()
  const secure = isDesktop || (window.isSecureContext !== false && Boolean(globalThis.crypto?.subtle))
  const valid = validRelayUrl(relayUrl)
  const status = discovery?.relayUrl === relayUrl ? discovery.status : undefined
  const busy = disabled || working || !valid

  useEffect(() => {
    setDiscovery(undefined)
    if (!secure || !valid) return
    const controller = new AbortController()
    void kivioLinkCloudApi.status(relayUrl, controller.signal).then((next) => {
      if (!controller.signal.aborted) setDiscovery({ relayUrl, status: next })
    }).catch(() => {
      if (!controller.signal.aborted) setDiscovery(undefined)
    })
    return () => controller.abort()
  }, [secure, valid, relayUrl])

  useEffect(() => () => request.current?.abort(), [])

  if (!secure) {
    return <p role="alert">{zh
      ? '请用 HTTPS 打开 Kivio，再登录 Kivio Link。'
      : 'Open Kivio over HTTPS to sign in to Kivio Link.'}</p>
  }

  function report(message: string) {
    if (onSignedIn) setError(message)
    else notifyError(message)
  }

  function cancel() {
    request.current?.abort()
    request.current = null
    setWorking(false)
    setPendingDeviceAuth(null)
    setCopiedDeviceLink(false)
  }

  async function signIn(provider: KivioLinkOAuthProviderId | 'password') {
    if (busy || request.current) return
    const controller = new AbortController()
    request.current = controller
    const { signal } = controller
    setError('')
    setWorking(true)
    try {
      if (provider === 'password') {
        if (!status?.passwordAuthEnabled) return
        await registry.signInKivioLink({ email: email.trim(), password, relayUrl }, signal)
        if (!signal.aborted) setPassword('')
      } else {
        await authorizeDevice(provider, signal)
      }
      if (!signal.aborted) onSignedIn?.()
    } catch (cause) {
      if (signal.aborted) return
      const isHttpErr = cause instanceof KivioLinkHttpError
      const reason = isHttpErr ? cause.reason : undefined
      const code = isHttpErr ? cause.code : undefined
      if (reason === 'expired_token' || code === 'expired_token') {
        report(zh ? '设备授权码已过期，请重新发起登录。' : 'Device code expired. Please sign in again.')
      } else if (reason === 'invalid_credentials' || code === 'invalid_credentials') {
        report(zh ? '邮箱或密码错误，请检查后重试。' : 'Invalid email or password. Please check and try again.')
      } else if (
        code === 'email_already_registered' ||
        reason === 'email_already_registered' ||
        code === 'email_already_exists' ||
        reason === 'email_already_exists'
      ) {
        report(zh ? '该邮箱已注册，请直接登录或更换邮箱。' : 'This email is already registered. Sign in or use another email.')
      } else if (
        reason === 'auth_rate_limited' ||
        code === 'auth_rate_limited' ||
        (isHttpErr && cause.status === 429)
      ) {
        report(zh ? '登录尝试过于频繁，请稍后再试。' : 'Too many sign-in attempts. Please wait a moment and try again.')
      } else {
        report(zh ? '无法登录 Kivio Link。请检查服务地址和授权状态后重试。'
          : 'Could not sign in to Kivio Link. Check the server URL and authorization, then retry.')
      }
    } finally {
      if (!signal.aborted) cancel()
    }
  }

  async function authorizeDevice(provider: KivioLinkOAuthProviderId, signal: AbortSignal) {
    const grant = await kivioLinkCloudApi.startDeviceAuth({
      relayUrl, clientId: isDesktop ? 'kivio-desktop' : 'kivio-web', scope: 'environments:all',
    }, signal)
    if (signal.aborted) return
    if (!grant.userCode || !grant.deviceCode) throw new Error('Invalid device grant')
    const launchUrl = buildKivioLinkOAuthStartUrl({
      relayUrl,
      provider,
      userCode: grant.userCode,
      ...(provider === 'google' ? { prompt: 'select_account' as const } : {}),
    })
    const expiresAt = Date.now() + grant.expiresIn * 1000
    setPendingDeviceAuth({ provider, userCode: grant.userCode, launchUrl })
    void openSystemBrowserUrl(launchUrl).catch(() => {
      if (!signal.aborted) report(zh ? '请点击下方按钮打开浏览器。' : 'Use the button below to open your browser.')
    })

    // The device code stays in this attempt, separate from the user-visible verification code.
    let interval = Math.max(30, grant.interval * 1000)
    let nextDelay = interval
    while (!signal.aborted) {
      await delay(Math.max(0, Math.min(nextDelay, expiresAt - Date.now())), signal)
      nextDelay = interval
      if (signal.aborted) return
      if (Date.now() >= expiresAt) {
        throw new KivioLinkHttpError({ status: 400, code: 'expired_token', message: 'Expired device code' })
      }
      let outcome: KivioLinkDeviceTokenPollResult
      try {
        outcome = await kivioLinkCloudApi.pollDeviceToken({ relayUrl, deviceCode: grant.deviceCode }, signal)
      } catch (pollErr) {
        if (signal.aborted) return
        if (pollErr instanceof KivioLinkHttpError) {
          if (pollErr.status === 429) {
            if (pollErr.retryAfterSeconds) {
              nextDelay = Math.max(interval, pollErr.retryAfterSeconds * 1000)
            } else {
              interval += 5000
              nextDelay = interval
            }
            continue
          }
          if (pollErr.status >= 500) {
            continue
          }
          throw pollErr
        }
        // Transient network error (e.g. Wi-Fi switch or brief disconnect): keep polling until expiresAt.
        continue
      }
      if (signal.aborted) return
      if (outcome.status === 'pending') {
        if (outcome.slowDown) {
          interval += 5000
          nextDelay = interval
        }
        continue
      }
      if (!outcome.accessToken) throw new Error('Invalid token response')
      const { accessToken, expiresIn, refreshToken } = outcome
      const user = await kivioLinkCloudApi.me({ relayUrl, accessToken }, signal)
      if (signal.aborted) return
      if (!user.id) throw new Error('Invalid user response')
      setPendingDeviceAuth(null)
      await registry.setCloudSession({
        user, accessToken, refreshToken, relayUrl, expiresAt: expiresIn > 0 ? Date.now() + expiresIn * 1000 : null,
      })
      return
    }
  }

  function submitPassword(event: FormEvent) {
    event.preventDefault()
    if (email.trim() && password) void signIn('password')
  }

  const enabled = (id: KivioLinkOAuthProviderId) =>
    status?.oauthProviders?.find((provider) => provider.id === id)?.enabled ?? !status?.oauthProviders
  const googleEnabled = enabled('google')
  const githubEnabled = enabled('github')
  const providerAvailabilityNotice = !valid
    ? (zh ? '请填写有效的 HTTPS 服务地址。' : 'Enter a valid HTTPS server URL.')
    : !googleEnabled && !githubEnabled
      ? (zh ? '当前服务暂未启用 Google 与 GitHub 登录。' : 'Google and GitHub sign-in are unavailable on this server.')
      : !googleEnabled || !githubEnabled
        ? (zh
            ? `当前服务暂未启用 ${googleEnabled ? 'GitHub' : 'Google'} 登录。`
            : `${googleEnabled ? 'GitHub' : 'Google'} sign-in is unavailable on this server.`)
        : null

  const serverField = (
    <Input
      className="w-72 max-w-full"
      mono
      aria-label={zh ? 'Kivio Link 服务地址' : 'Kivio Link server URL'}
      value={relayUrlDraft}
      onChange={(url) => {
        setError('')
        setPassword('')
        setRelayUrlDraft(url)
      }}
      disabled={disabled || working}
    />
  )

  return (
    <div className="space-y-3">
      <div className="flex flex-wrap items-center gap-2">
        {onSignedIn && serverField}
        <Button
          variant={onSignedIn ? 'primary' : 'default'}
          disabled={busy || !googleEnabled}
          onClick={() => void signIn('google')}
        >
          <GoogleMarkIcon />
          {zh ? '使用 Google 登录' : 'Continue with Google'}
        </Button>
        <Button
          variant={onSignedIn ? 'primary' : 'default'}
          disabled={busy || !githubEnabled}
          onClick={() => void signIn('github')}
        >
          <GitHubMarkIcon />
          {zh ? '使用 GitHub 登录' : 'Continue with GitHub'}
        </Button>
        {!onSignedIn && relayUrl === DEFAULT_KIVIO_LINK_PUBLIC_URL && (
          <IconButton
            label={zh ? '自定义服务地址' : 'Customize server URL'}
            aria-expanded={editingServer}
            disabled={disabled || working}
            onClick={() => setEditingServer(!editingServer)}
          >
            <Settings2 size={15} aria-hidden="true" />
          </IconButton>
        )}
      </div>

      {!onSignedIn && editingServer && (
        <label className="grid gap-1.5 text-xs text-[var(--text-muted)]">
          {zh ? 'Kivio Link 服务地址' : 'Kivio Link server URL'}
          {serverField}
        </label>
      )}

      {providerAvailabilityNotice && (
        <p className="text-xs text-[var(--text-muted)]">{providerAvailabilityNotice}</p>
      )}

      {working && !pendingDeviceAuth && (
        <p role="status">{zh ? '正在登录…' : 'Signing in…'}</p>
      )}
      {pendingDeviceAuth && (
        <div className="space-y-2.5 rounded-xl border border-[var(--border)] bg-[var(--theme-surface-soft)] p-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="text-xs text-[var(--text-muted)]">
              {zh
                ? `请在${isDesktop ? '系统浏览器' : '浏览器'}中完成 ${pendingDeviceAuth.provider === 'google' ? 'Google' : 'GitHub'} 授权，并核对以下设备验证码：`
                : `Complete ${pendingDeviceAuth.provider === 'google' ? 'Google' : 'GitHub'} sign-in in your ${isDesktop ? 'system browser' : 'browser'} and confirm this device code:`}
            </span>
            <code className="select-all rounded-lg border border-[var(--border)] bg-[var(--bg)] px-2.5 py-1 font-mono text-sm font-semibold tracking-wider text-[var(--text)]">
              {pendingDeviceAuth.userCode}
            </code>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <Button
              size="sm"
              onClick={() => {
                void openSystemBrowserUrl(pendingDeviceAuth.launchUrl).catch(() => {
                  report(zh ? '无法打开浏览器。' : 'Could not open your browser.')
                })
              }}
            >
              <ExternalLink size={13} aria-hidden="true" />
              {isDesktop
                ? (zh ? '重新打开浏览器' : 'Reopen browser')
                : (zh ? '打开授权页面' : 'Open sign-in page')}
            </Button>
            <Button
              size="sm"
              onClick={() => {
                void copyTextToClipboard(pendingDeviceAuth.launchUrl)
                  .then(() => {
                    setCopiedDeviceLink(true)
                    window.setTimeout(() => setCopiedDeviceLink(false), 1500)
                  })
                  .catch(() => {
                    report(zh ? '无法复制链接。' : 'Could not copy the link.')
                  })
              }}
            >
              {copiedDeviceLink ? (
                <Check size={13} aria-hidden="true" />
              ) : (
                <Copy size={13} aria-hidden="true" />
              )}
              {zh ? '复制链接' : 'Copy link'}
            </Button>
            <Button
              size="sm"
              variant="ghost"
              onClick={cancel}
            >
              {zh ? '取消' : 'Cancel'}
            </Button>
          </div>
        </div>
      )}
      {error && <p role="alert" className="remote-web-error">{error}</p>}
      {status?.passwordAuthEnabled && !pendingDeviceAuth && (
        <form onSubmit={submitPassword}>
          <label>
            {zh ? '邮箱' : 'Email'}
            <Input type="email" autoComplete="email" required value={email} onChange={setEmail} disabled={busy} />
          </label>
          <label>
            {zh ? '密码' : 'Password'}
            <Input type="password" autoComplete="current-password" required value={password} onChange={setPassword} disabled={busy} />
          </label>
          <Button type="submit" disabled={busy || !email.trim() || !password}>
            {zh ? '使用密码登录' : 'Sign in with password'}
          </Button>
        </form>
      )}
    </div>
  )
}
