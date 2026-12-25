import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent, type ReactNode } from 'react'
import { Cloud, KeyRound } from 'lucide-react'
import { pruneBrowserPush } from './api/browserPush'
import { ClientStorageError } from './api/environmentContracts'
import {
  checkRemoteSession,
  formatRemotePolicyError,
  installRemoteTauriBridge,
  loginRemote,
  logoutRemote,
  RemoteHttpError,
  type RemoteConnectionStatus,
} from './api/remoteBridge'
import { deviceLabels } from './components/deviceLabels'
import { DeviceGlyph } from './components/DeviceGlyph'
import { RemoteWebSessionContext } from './components/remoteWebSession'
import { Button } from './components/Button'
import {
  ConnectionBlockedError,
  ConnectionDiagnosisPanel,
  consumeWindowPairingFragment,
  createRegistrySessionSource,
  getSharedEnvironmentRegistry,
  isPrivateNetworkHost,
  isConnectionAttemptError,
  openEnvironmentRoute,
  presentConnectionDiagnosis,
  useEnvironmentNavigation, useEditorOwner,
  useEnvironmentRuntimeSnapshot,
} from './environment-runtime/public/index'
import { Input } from './settings/public/controls'
import { KivioLinkSignIn } from './settings/public/kivioLink'

const labels = {
  zh: {
    heading: '远程访问',
    description: '在目标设备的「远程访问」中生成配对码，或使用访问口令。',
    lanCode: '一次性配对码',
    lanInfo: '当前局域网连接未加密。请仅在可信网络使用本机的一次性配对码。跨设备连接和云登录需要 HTTPS。',
    secureRequired: '请通过 HTTPS 打开 Kivio，或在目标设备的局域网页面使用一次性配对码。',
    invalidTarget: '请填写有效的宿主机 HTTP 或 HTTPS 地址。',
    modeDirect: '口令 / 配对码直连',
    modeCloud: 'Kivio Link 账号',
    credential: '访问口令或配对码',
    hostUrl: '目标主机地址（跨源选填）',
    device: '设备名称（可选）',
    defaultDevice: '浏览器',
    signIn: '登录',
    signOut: '退出远程会话',
    verify: '正在检查会话…',
    signingIn: '正在连接…',
    denied: '口令、配对码或账号凭据无效，配对码也可能已过期。',
    limited: '尝试次数过多，请稍后重试。',
    unavailable: '无法连接宿主机，请检查下方诊断或稍后重试。',
    loading: '正在打开工作台…',
    failed: '无法加载工作台。请确认宿主机上的 Kivio 服务正在运行。',
    retry: '重新加载',
    logoutFailed: '退出失败，请重试。',
    revoked: '此设备的授权已失效，请重新配对或选择其他设备。',
    offlineLogout: '已从此浏览器退出。部分设备未确认撤销，请在对应宿主的远程访问设置里检查已授权会话。',
    storageFailed: '浏览器无法保存或清除登录状态。请检查站点存储权限和可用空间。',
    pickHost: '选择要连接的远程主机',
    noHosts: '这个账号还没有关联设备。请在目标设备上登录 Kivio Link 并允许远程访问，设备会自动出现。',
    refresh: '刷新设备',
    leaveAccount: '退出 Kivio Link',
    connectHost: '进入工作台',
  },
  en: {
    heading: 'Remote access',
    description: 'Enter a host token or generate a pairing code in Remote Access on the other device.',
    lanCode: 'One-time pairing code',
    lanInfo: 'This LAN connection is unencrypted. Use a one-time code for this host only on a trusted network. Other hosts and cloud sign-in require HTTPS.',
    secureRequired: 'Open Kivio over HTTPS or use a one-time code on the target host’s LAN page.',
    invalidTarget: 'Enter a valid HTTP or HTTPS host address.',
    modeDirect: 'Direct token / code',
    modeCloud: 'Kivio Link account',
    credential: 'Access credential or pairing code',
    hostUrl: 'Host URL (optional for cross-origin)',
    device: 'Device name (optional)',
    defaultDevice: 'Browser',
    signIn: 'Sign in',
    signOut: 'Sign out of Remote Web',
    verify: 'Checking your session…',
    signingIn: 'Connecting…',
    denied: 'The credential or pairing code is invalid, or the code has expired.',
    limited: 'Too many attempts. Try again later.',
    unavailable: 'Could not reach the host. Check diagnostics below or try again shortly.',
    loading: 'Opening the workbench…',
    failed: 'Could not load the workbench. Check that Kivio is running on the host.',
    retry: 'Reload',
    logoutFailed: 'Could not sign out. Try again.',
    revoked: 'Access to this host has ended. Pair again or choose another host.',
    offlineLogout: 'Signed out locally. Some sessions could not be confirmed revoked. Check remote access on those hosts.',
    storageFailed: 'Could not save or clear sign-in data. Check browser storage permissions and available space.',
    pickHost: 'Choose an environment',
    noHosts: 'No devices are linked to this account yet. Sign in on the host and allow remote access. Devices will appear automatically.',
    refresh: 'Refresh devices',
    leaveAccount: 'Sign out of Kivio Link',
    connectHost: 'Open workbench',
  },
}

type Stage = 'verify' | 'sign-in' | 'pick-env' | 'loading' | 'ready' | 'failed' | 'ended'

class PairingInputError extends Error {}

function clearRemoteRoute() {
  const url = new URL(window.location.href)
  url.searchParams.delete('env')
  window.history.replaceState(null, '', url.pathname + url.search)
}

function describePairingError(cause: unknown, t: (typeof labels)['en']): string {
  if (cause instanceof PairingInputError) return cause.message
  if (cause instanceof ClientStorageError) return t.storageFailed
  if (cause instanceof RemoteHttpError) {
    if (cause.code) {
      return formatRemotePolicyError(
        { code: cause.code, requiredTier: cause.requiredTier, rawMessage: cause.rawMessage },
        { lang: t === labels.zh ? 'zh' : 'en' },
      )
    }
    return cause.status === 401 ? t.denied : cause.status === 429 ? t.limited : t.unavailable
  }
  if (isConnectionAttemptError(cause) && cause instanceof ConnectionBlockedError) {
    return cause.reason === 'authentication' || cause.httpStatus === 401 ? t.denied : cause.detail
  }
  return t.unavailable
}

export function RemoteWebGate({
  onAuthenticated,
  children,
}: {
  onAuthenticated: () => Promise<void | (() => void)>
  children: ReactNode
}) {
  const lang = navigator.language.startsWith('zh') ? 'zh' : 'en'
  const zh = lang === 'zh'
  const t = labels[lang]
  const registry = getSharedEnvironmentRegistry()
  const routeOwner = useEditorOwner(registry)
  const runtimeSnap = useEnvironmentRuntimeSnapshot(registry)

  // Choose the protocol before sending the first request. A failed DPoP exchange
  // must never fall through to cookie authentication.
  const insecure = window.isSecureContext === false
  const [pairedFragment] = useState(() => consumeWindowPairingFragment())
  const [stage, setStage] = useState<Stage>('verify')
  const [authTab, setAuthTab] = useState<'direct' | 'cloud'>('direct')
  const [status, setStatus] = useState<RemoteConnectionStatus>('connecting')
  const [credential, setCredential] = useState('')
  const [hostUrl, setHostUrl] = useState(() =>
    !insecure && pairedFragment?.hostUrl && pairedFragment.hostUrl !== window.location.origin
      ? pairedFragment.hostUrl
      : '',
  )
  const [device, setDevice] = useState('')
  const [useRegistryTransport, setUseRegistryTransport] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const lifecycle = useRef<AbortController>()
  const sessionSource = useMemo(
    () => (useRegistryTransport ? createRegistrySessionSource(registry) : undefined),
    [registry, useRegistryTransport],
  )

  const pair = useCallback(async (address: string, code: string, deviceLabel: string, signal?: AbortSignal) => {
    let url: URL
    try {
      url = new URL(address)
    } catch {
      throw new PairingInputError(t.invalidTarget)
    }
    if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password || url.search || url.hash) {
      throw new PairingInputError(t.invalidTarget)
    }
    if (insecure) {
      // The existing cookie endpoint accepts master tokens too. Keep them off plain HTTP.
      if (url.protocol !== 'http:' || url.origin !== location.origin || url.pathname !== '/'
          || !isPrivateNetworkHost(url.hostname) || !/^[A-Za-z0-9_-]{16}$/.test(code)) {
        throw new PairingInputError(t.secureRequired)
      }
      await loginRemote(code, deviceLabel, signal)
      if (!await checkRemoteSession(signal)) throw new PairingInputError(t.denied)
      clearRemoteRoute()
      return false
    }
    if (!window.crypto?.subtle) throw new PairingInputError(t.secureRequired)
    const entry = await registry.pairDirectEnvironment({
      httpBaseUrl: url.href, pairingCode: code, clientLabel: deviceLabel,
    })
    if (!signal?.aborted) openEnvironmentRoute(registry, entry.target.environmentId, '#chat')
    return true
  }, [insecure, registry, t])

  useEffect(() => {
    const lifetime = new AbortController()
    lifecycle.current = lifetime
    const signal = lifetime.signal
    void (async () => {
      try {
        if (!insecure) await registry.start()
        if (signal.aborted) return

        if (pairedFragment?.secret) {
          const targetHost = pairedFragment.hostUrl || window.location.origin
          const useRegistry = await pair(targetHost, pairedFragment.secret, t.defaultDevice, signal)
          if (signal.aborted) return
          setUseRegistryTransport(useRegistry)
          setStage('loading')
          return
        }

        if (!insecure && registry.getSnapshot().entries.length > 0) {
          setUseRegistryTransport(true)
          setStage('loading')
          return
        }

        const valid = await checkRemoteSession(signal)
        if (signal.aborted) return
        setUseRegistryTransport(false)
        if (valid) setStage('loading')
        else if (!insecure && registry.getSnapshot().cloudUser) setStage('pick-env')
        else setStage('sign-in')
      } catch (cause) {
        if (!signal.aborted) {
          setError(describePairingError(cause, t))
          setStage('sign-in')
        }
      }
    })()
    return () => lifetime.abort()
  }, [insecure, pair, pairedFragment, registry, t])

  const authenticated = stage === 'loading' || stage === 'ready' || stage === 'failed'
  useEnvironmentNavigation(registry, authenticated && useRegistryTransport)
  useEffect(() => {
    if (!authenticated || !useRegistryTransport || busy) return
    const state = runtimeSnap.states[routeOwner]
    if (runtimeSnap.entries.length &&
      !(state?.phase === 'blocked' && state.lastFailure?.failureCause === 'session_revoked')) return
    clearRemoteRoute()
    setError(t.revoked)
    setAuthTab('direct')
    setStage(runtimeSnap.entries.length > 1 || runtimeSnap.cloudUser ? 'pick-env' : 'sign-in')
  }, [authenticated, busy, runtimeSnap, routeOwner, t, useRegistryTransport])
  useEffect(() => registry.onBrowserSignOut(() => {
    lifecycle.current?.abort()
    clearRemoteRoute()
    setStage('ended')
    window.location.reload()
  }), [registry])
  useEffect(() => {
    if (!authenticated) return
    let active = true
    let teardownAuthenticated: (() => void) | undefined
    const stopBridge = installRemoteTauriBridge({
      onStatusChange: setStatus,
      onRevoked: () => {
        clearRemoteRoute()
        setStage('ended')
        window.location.reload()
      },
      ...(sessionSource ? { sessionSource } : {}),
    })
    void onAuthenticated().then(
      (teardown) => {
        if (!active) {
          if (typeof teardown === 'function') {
            try {
              teardown()
            } catch {
              // Ignore teardown errors after leaving authenticated stage.
            }
          }
          return
        }
        if (typeof teardown === 'function') {
          teardownAuthenticated = teardown
        }
        setStage('ready')
      },
      (cause) => {
        if (!active) return
        if (isConnectionAttemptError(cause) && cause instanceof ConnectionBlockedError) {
          setError(describePairingError(cause, t))
          setStage(registry.getSnapshot().entries.length > 1 ? 'pick-env' : 'sign-in')
          return
        }
        setStage('failed')
      },
    )
    return () => {
      active = false
      const teardown = teardownAuthenticated
      teardownAuthenticated = undefined
      if (teardown) {
        try {
          teardown()
        } catch {
          // Ignore teardown errors while unmounting.
        }
      }
      queueMicrotask(stopBridge)
    }
  }, [authenticated, onAuthenticated, registry, sessionSource, t])

  async function signInDirect(event: FormEvent) {
    event.preventDefault()
    if (busy || !credential.trim()) return
    setBusy(true)
    setError('')
    try {
      const targetOrigin = hostUrl.trim() || window.location.origin
      const useRegistry = await pair(targetOrigin, credential.trim(), device.trim() || t.defaultDevice)
      setUseRegistryTransport(useRegistry)
      setCredential('')
      setStage('loading')
    } catch (cause) {
      setError(describePairingError(cause, t))
    } finally {
      setBusy(false)
    }
  }

  async function updateCloudAccount(action: 'refresh' | 'sign-out') {
    setBusy(true)
    setError('')
    try {
      if (action === 'refresh') {
        await registry.refreshCloudEnvironments()
      } else {
        await registry.signOutKivioLink()
        clearRemoteRoute()
        setStage('sign-in')
      }
    } catch {
      setError(action === 'refresh' ? t.unavailable : t.logoutFailed)
    } finally {
      setBusy(false)
    }
  }

  function openEnvironmentFromPicker(environmentId: string) {
    openEnvironmentRoute(registry, environmentId, '#chat')
    const supState = registry.getSupervisor(environmentId)?.getState()
    if (supState?.phase !== 'connected' && supState?.phase !== 'connecting') {
      registry.retryEnvironment(environmentId)
    }
    setUseRegistryTransport(true)
    setStage('loading')
  }

  async function signOut() {
    setBusy(true)
    setError('')
    try {
      // Revoke even disconnected hosts locally. Push service availability
      // must not hold up credential revocation or prevent signing out.
      await Promise.race([
        pruneBrowserPush(new Set()).catch(() => {}),
        new Promise(resolve => window.setTimeout(resolve, 2000)),
      ])
      if (useRegistryTransport) {
        const { unconfirmed } = await registry.signOutRemoteWeb()
        if (unconfirmed) {
          clearRemoteRoute()
          setStage('ended')
          setError(t.offlineLogout)
          setBusy(false)
          return
        }
      } else {
        await logoutRemote()
      }
      clearRemoteRoute()
      setStage('ended')
      window.location.reload()
    } catch (cause) {
      if (useRegistryTransport) {
        clearRemoteRoute()
        setStage('ended')
      }
      setError(cause instanceof ClientStorageError ? t.storageFailed : t.logoutFailed)
      setBusy(false)
    }
  }

  const displayName = deviceLabels(runtimeSnap.entries)
  return (
    <>
      {stage === 'ready' ? (
        <RemoteWebSessionContext.Provider value={{ status, busy, error, signOut }}>
          {children}
        </RemoteWebSessionContext.Provider>
      ) : (
        <div className="remote-web-login custom-scrollbar" lang={lang}>
          <main className="remote-web-login-card">
            <header>
              <img alt="" src="/icon.png" width={36} height={36} />
              <h1>
                Kivio · {t.heading}
              </h1>
            </header>

            {stage === 'sign-in' ? (
              <div className="space-y-3">
                <div className="remote-auth-modes" role="group" aria-label={zh ? '连接方式' : 'Connection method'}>
                  <Button
                    size="sm"
                    fullWidth
                    aria-pressed={authTab === 'direct'}
                    variant={authTab === 'direct' ? 'default' : 'ghost'}
                    onClick={() => {
                      setAuthTab('direct')
                      setError('')
                    }}
                  >
                    <KeyRound size={13} aria-hidden="true" />
                    {insecure ? t.lanCode : t.modeDirect}
                  </Button>
                  <Button
                    size="sm"
                    fullWidth
                    aria-pressed={authTab === 'cloud'}
                    variant={authTab === 'cloud' ? 'default' : 'ghost'}
                    onClick={() => {
                      setAuthTab('cloud')
                      setError('')
                    }}
                  >
                    <Cloud size={13} aria-hidden="true" />
                    {t.modeCloud}
                  </Button>
                </div>

                {authTab === 'direct' ? (
                  <form onSubmit={signInDirect}>
                    <p>{insecure ? t.lanInfo : t.description}</p>
                    <label>
                      {insecure ? t.lanCode : t.credential}
                      <Input
                        type="password"
                        autoComplete={insecure ? 'one-time-code' : 'current-password'}
                        required
                        value={credential}
                        onChange={setCredential}
                        disabled={busy}
                      />
                    </label>
                    {!insecure && <label>
                      {t.hostUrl}
                      <Input
                        autoComplete="url"
                        placeholder="https://..."
                        value={hostUrl}
                        onChange={setHostUrl}
                        disabled={busy}
                      />
                    </label>}
                    <label>
                      {t.device}
                      <Input
                        autoComplete="off"
                        maxLength={120}
                        value={device}
                        onChange={setDevice}
                        disabled={busy}
                      />
                    </label>
                    {error && (
                      <p role="alert" className="remote-web-error">
                        {error}
                      </p>
                    )}
                    <Button
                      type="submit"
                      variant="primary"
                      fullWidth
                      disabled={busy || !credential.trim()}
                    >
                      {busy ? t.signingIn : t.signIn}
                    </Button>
                  </form>
                ) : (
                  <KivioLinkSignIn
                    zh={zh}
                    initialRelayUrl={runtimeSnap.cloudRelayUrl}
                    onSignedIn={() => {
                      setError('')
                      setStage('pick-env')
                    }}
                  />
                )}
              </div>
            ) : stage === 'pick-env' ? (
              <div className="space-y-3">
                {runtimeSnap.cloudStatus === 'expired' ? (
                  <>
                    <p>{zh ? 'Kivio Link 登录已过期，请重新登录。' : 'Kivio Link sign-in expired. Sign in again.'}</p>
                    <KivioLinkSignIn zh={zh} initialRelayUrl={runtimeSnap.cloudRelayUrl} onSignedIn={() => setError('')} />
                  </>
                ) : (
                  <p>{runtimeSnap.entries.length ? t.pickHost : t.noHosts}</p>
                )}
                {error && <p role="alert" className="remote-web-error">{error}</p>}
                {runtimeSnap.entries.map((entry) => {
                  const envId = entry.target.environmentId
                  const envState = runtimeSnap.states[envId]
                  const cloudStatus = runtimeSnap.cloudEnvironments.find(
                    (c) => c.environmentId === envId,
                  )
                  const diagnosis = envState
                    ? presentConnectionDiagnosis({
                        hostLabel: entry.target.label,
                        state: envState,
                        via: entry.target.kind === 'KivioLink' ? 'relay' : 'direct',
                        relayStatus: cloudStatus,
                        zh,
                      })
                    : null
                  return (
                    <div
                      key={envId}
                      className="space-y-2 border-b border-[var(--theme-surface-border)] pb-3"
                    >
                      <div className="flex items-center justify-between gap-2">
                        <DeviceGlyph kind={entry.target.kind} size={21} />
                        <span className="min-w-0 flex-1 truncate font-medium text-[var(--text)]" title={displayName(entry)}>{displayName(entry)}</span>
                        <Button
                          size="sm"
                          variant="primary"
                          disabled={busy || !entry.enabled}
                          onClick={() => openEnvironmentFromPicker(envId)}
                        >
                          {t.connectHost}
                        </Button>
                      </div>
                      {diagnosis && (
                        <ConnectionDiagnosisPanel
                          hostLabel={entry.target.label}
                          diagnosis={diagnosis}
                          zh={zh}
                          onRetry={() => registry.retryEnvironment(envId)}
                        />
                      )}
                    </div>
                  )
                })}
                {runtimeSnap.cloudUser && (
                  <div className="flex flex-wrap gap-2">
                    {runtimeSnap.cloudStatus !== 'expired' && (
                      <Button size="sm" disabled={busy} onClick={() => void updateCloudAccount('refresh')}>
                        {t.refresh}
                      </Button>
                    )}
                    <Button size="sm" variant="ghost" disabled={busy} onClick={() => void updateCloudAccount('sign-out')}>
                      {t.leaveAccount}
                    </Button>
                  </div>
                )}
              </div>
            ) : stage === 'ended' && error ? (
              <div className="space-y-3">
                <p role="alert">{error}</p>
                {error === t.offlineLogout ? (
                  <Button onClick={() => window.location.reload()}>{t.retry}</Button>
                ) : (
                  <Button disabled={busy} onClick={() => void signOut()}>{t.signOut}</Button>
                )}
              </div>
            ) : stage === 'failed' ? (
              <div className="remote-web-login-retry">
                <p role="alert">{error || t.failed}</p>
                <div className="flex flex-wrap gap-2">
                  <Button onClick={() => window.location.reload()}>{t.retry}</Button>
                  <Button variant="ghost" disabled={busy} onClick={() => void signOut()}>
                    {t.signOut}
                  </Button>
                </div>
              </div>
            ) : (
              <div className="space-y-3">
                <p role="status">{stage === 'loading' ? t.loading : t.verify}</p>
                {stage === 'loading' && (
                  <Button variant="ghost" disabled={busy} onClick={() => void signOut()}>{t.signOut}</Button>
                )}
                {stage === 'loading' && useRegistryTransport && (() => {
                  const activeEntry = runtimeSnap.entries.find(
                    (e) => e.target.environmentId === routeOwner,
                  )
                  const activeState = runtimeSnap.states[routeOwner]
                  if (!activeEntry || !activeState || activeState.phase === 'connected') return null
                  const cloudStatus = runtimeSnap.cloudEnvironments.find(
                    (c) => c.environmentId === activeEntry.target.environmentId,
                  )
                  const diagnosis = presentConnectionDiagnosis({
                    hostLabel: activeEntry.target.label,
                    state: activeState,
                    via: activeEntry.target.kind === 'KivioLink' ? 'relay' : 'direct',
                    relayStatus: cloudStatus,
                    zh,
                  })
                  return (
                    <div className="space-y-2">
                      {diagnosis && (
                        <ConnectionDiagnosisPanel
                          hostLabel={activeEntry.target.label}
                          diagnosis={diagnosis}
                          zh={zh}
                          onRetry={() => registry.retryEnvironment(activeEntry.target.environmentId)}
                        />
                      )}
                      {runtimeSnap.entries.length > 1 && (
                        <Button size="sm" variant="ghost" onClick={() => setStage('pick-env')}>
                          {t.pickHost}
                        </Button>
                      )}
                    </div>
                  )
                })()}
              </div>
            )}
          </main>
        </div>
      )}
    </>
  )
}
