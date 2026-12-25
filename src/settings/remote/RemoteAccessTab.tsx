import { useEffect, useId, useState } from 'react'
import { AlertTriangle, Check, Cloud, Copy, Globe, KeyRound, QrCode, RefreshCw, ShieldCheck, Terminal, Wifi } from 'lucide-react'
import {
  desktopDirectDiscoveryApi,
  type TailscaleStatusInfo,
} from '../../api/environmentContracts'
import {
  remoteWebCreatePairing,
  remoteWebResetMasterToken,
  remoteWebCopyMasterToken,
  remoteWebRevokeSession,
  remoteWebSnapshot,
  remoteWebUpdateConfig,
  subscribeRemoteWebChanged,
  type RemoteWebConfig,
  type RemoteWebPairingInfo,
  type RemoteWebSnapshot,
} from '../../api/remoteWebContracts'
import { api } from '../../api/tauri'
import { OperationNotice } from '../../components/AppNotice'
import { DeviceGlyph } from '../../components/DeviceGlyph'
import { Button } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import { confirmDialog } from '../../components/dialogQueue'
import type { Lang } from '../../components/i18n'
import { SettingRow, SettingsGroup } from '../components'
import { Input, Select, Toggle } from '../public/controls'
import { KivioLinkEnvironmentsSection } from './KivioLinkEnvironmentsSection'

function mobilePairingAddress(raw: string) {
  const value = raw.trim()
  if (!/^https:\/\/[^/?#@\\\s]+(?:\/[^?#\\\s]*)?$/i.test(value)) return ''
  try {
    const url = new URL(value)
    if (url.hostname === 'localhost' || url.hostname === '[::1]' || /^127\./.test(url.hostname)) return ''
    return url.href.replace(/\/+$/, '')
  } catch {
    return ''
  }
}

function StatusBadge({ active, children }: { active: boolean; children: string }) {
  return (
    <span
      className={`inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 text-xs font-medium ${
        active
          ? 'bg-[var(--success-soft)] text-[var(--success)]'
          : 'bg-[var(--bg-pill)] text-[var(--text-muted)]'
      }`}
    >
      <span
        aria-hidden="true"
        className={`size-1.5 rounded-full ${active ? 'bg-[var(--success)]' : 'bg-[var(--text-faint)]'}`}
      />
      {children}
    </span>
  )
}

function CopyValue({
  value,
  copyLabel,
  copiedLabel,
  recentlyCopied,
  disabled,
  onCopy,
}: {
  value: string
  copyLabel: string
  copiedLabel: string
  recentlyCopied: boolean
  disabled: boolean
  onCopy: () => void
}) {
  return (
    <div className="flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--bg-input-subtle)] px-3 py-2">
      <code className="min-w-0 grow basis-48 wrap-anywhere bg-transparent p-0 font-mono text-xs text-[var(--text)]">
        {value}
      </code>
      <Button size="sm" disabled={disabled} onClick={onCopy}>
        {recentlyCopied ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
        {recentlyCopied ? copiedLabel : copyLabel}
      </Button>
    </div>
  )
}

function formatCountdown(remainingMs: number): string {
  const totalSeconds = Math.max(0, Math.ceil(remainingMs / 1000))
  const minutes = Math.floor(totalSeconds / 60)
  const seconds = totalSeconds % 60
  return `${minutes}:${String(seconds).padStart(2, '0')}`
}

export function RemoteAccessTab({ lang }: { lang: Lang }) {
  const id = useId()
  const [page, setPage] = useState<'link' | 'web'>('link')
  // Load the web service on demand, then keep both panels mounted during pairing.
  const [webVisited, setWebVisited] = useState(false)
  const tabs = [
    { key: 'link', label: 'Kivio Link', Icon: Cloud },
    { key: 'web', label: lang === 'zh' ? '网页访问' : 'Web access', Icon: Globe },
  ] as const

  function selectPage(key: typeof page) {
    setPage(key)
    if (key === 'web') setWebVisited(true)
  }

  return (
    <div className="space-y-4">
      <div className="border-b border-[var(--border)]">
        <div role="tablist" aria-label={lang === 'zh' ? '远程访问' : 'Remote access'} className="usage-nav-tabs">
          {tabs.map(({ key, label, Icon }) => (
            <button
              key={key}
              type="button"
              role="tab"
              id={`${id}-${key}`}
              aria-controls={`${id}-${key}-panel`}
              aria-selected={page === key}
              tabIndex={page === key ? 0 : -1}
              className={`usage-nav-tab${page === key ? ' active' : ''}`}
              onClick={() => selectPage(key)}
              onKeyDown={event => {
                if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return
                event.preventDefault()
                const next = key === 'link' ? 'web' : 'link'
                selectPage(next)
                document.getElementById(`${id}-${next}`)?.focus()
              }}
            >
              <span className="flex items-center gap-1.5">
                <Icon size={15} aria-hidden="true" />
                {label}
              </span>
            </button>
          ))}
        </div>
      </div>
      <div role="tabpanel" id={`${id}-link-panel`} aria-labelledby={`${id}-link`} hidden={page !== 'link'}>
        <KivioLinkEnvironmentsSection lang={lang} />
      </div>
      <div role="tabpanel" id={`${id}-web-panel`} aria-labelledby={`${id}-web`} hidden={page !== 'web'}>
        {webVisited && <WebAccessSettings lang={lang} />}
      </div>
    </div>
  )
}

function WebAccessSettings({ lang }: { lang: Lang }) {
  const zh = lang === 'zh'
  const [snapshot, setSnapshot] = useState<RemoteWebSnapshot | null>(null)
  const [loadFailed, setLoadFailed] = useState(false)
  const [loadAttempt, setLoadAttempt] = useState(0)
  const [busy, setBusy] = useState(false)
  const [copiedKey, setCopiedKey] = useState<string | null>(null)
  const [portDraft, setPortDraft] = useState<string | null>(null)
  const [hostDraft, setHostDraft] = useState<string | null>(null)
  const [preferredBase, setPreferredBase] = useState<string | null>(null)
  const [mobileAddress, setMobileAddress] = useState('')
  const [pairing, setPairing] = useState<{ info: RemoteWebPairingInfo; scope: string } | null>(null)
  const [nowMs, setNowMs] = useState(() => Date.now())
  const [tailscale, setTailscale] = useState<TailscaleStatusInfo | null>(null)
  const [tailscaleBusy, setTailscaleBusy] = useState(false)
  const portErrorId = useId()

  useEffect(() => {
    let active = true
    let receivedEvent = false
    let unsubscribe: (() => void) | undefined

    async function load() {
      try {
        unsubscribe = await subscribeRemoteWebChanged(next => {
          if (!active) return
          receivedEvent = true
          setSnapshot(next)
        })
        if (!active) {
          unsubscribe()
          return
        }
      } catch (error) {
        if (!active) return
        notifyError(String(error))
      }

      try {
        const next = await remoteWebSnapshot()
        if (active && !receivedEvent) setSnapshot(next)
      } catch (error) {
        if (!active || receivedEvent) return
        setLoadFailed(true)
        notifyError(String(error))
      }
    }

    void load()
    return () => {
      active = false
      unsubscribe?.()
    }
  }, [loadAttempt])

  useEffect(() => {
    if (!pairing) return
    const remaining = Math.max(0, pairing.info.expiresAt - Date.now())
    const expireTimer = window.setTimeout(() => setPairing(null), remaining)
    const tickTimer = window.setInterval(() => setNowMs(Date.now()), 1000)
    return () => {
      window.clearTimeout(expireTimer)
      window.clearInterval(tickTimer)
    }
  }, [pairing])

  useEffect(() => {
    if (!copiedKey) return
    const timer = window.setTimeout(() => setCopiedKey(null), 1800)
    return () => window.clearTimeout(timer)
  }, [copiedKey])

  const snapshotPort = snapshot?.config.port
  const snapshotRunning = snapshot?.running
  useEffect(() => {
    let active = true
    void desktopDirectDiscoveryApi
      .tailscaleStatus()
      .then(info => {
        if (active) setTailscale(info)
      })
      .catch(() => {})
    return () => {
      active = false
    }
  }, [snapshotPort, snapshotRunning])

  async function refreshTailscale() {
    if (tailscaleBusy) return
    setTailscaleBusy(true)
    try {
      const next = await desktopDirectDiscoveryApi.tailscaleStatus()
      setTailscale(next)
    } catch (error) {
      notifyError(error instanceof Error ? error.message : String(error))
    } finally {
      setTailscaleBusy(false)
    }
  }

  async function toggleTailscaleServe(enabled: boolean) {
    if (busy || tailscaleBusy) return
    setTailscaleBusy(true)
    try {
      const next = await desktopDirectDiscoveryApi.setTailscaleServe(enabled)
      setTailscale(next)
      if (enabled && next.httpsUrl) {
        setPreferredBase(next.httpsUrl)
        setPairing(null)
      } else if (!enabled && preferredBase && preferredBase === tailscale?.httpsUrl) {
        setPreferredBase(null)
        setPairing(null)
      }
      try {
        setSnapshot(await remoteWebSnapshot())
      } catch {
        // Subscription event will still synchronize the snapshot if available.
      }
    } catch (error) {
      notifyError(error instanceof Error ? error.message : String(error))
    } finally {
      setTailscaleBusy(false)
    }
  }

  async function run(action: () => Promise<void>) {
    if (busy) return
    setBusy(true)
    try {
      await action()
    } catch (error) {
      notifyError(String(error))
    } finally {
      setBusy(false)
    }
  }

  async function copy(key: string, value: string) {
    await api.chatWriteClipboardText(value)
    setCopiedKey(key)
  }

  if (!snapshot) {
    return loadFailed
      ? (
        <Button onClick={() => { setLoadFailed(false); setLoadAttempt(attempt => attempt + 1) }}>
          {zh ? '重新加载远程访问设置' : 'Reload remote access settings'}
        </Button>
      )
      : <p role="status" className="kv-row-desc">{zh ? '正在加载远程访问设置…' : 'Loading remote access settings…'}</p>
  }

  const { config, network } = snapshot
  const portValue = portDraft ?? String(config.port)
  const port = Number(portValue)
  const portInvalid = !Number.isInteger(port) || port < 1024 || port > 65535
  const hostHint = hostDraft ?? config.sshHostHint
  const enableLabel = zh ? '启用远程网页服务' : 'Enable Remote Web Service'
  const autoStartLabel = zh ? '应用启动时自动开启' : 'Auto-start on app launch'
  const bindLabel = zh ? '绑定模式' : 'Bind mode'
  const portLabel = zh ? '端口' : 'Port'
  const hostLabel = zh ? 'SSH 主机（选填）' : 'SSH host hint (optional)'
  const pairingLabel = zh ? '配对地址' : 'Pairing address'
  const resetLabel = zh ? '重置口令并让所有设备下线' : 'Reset Token & Sign Out All'
  const copiedText = zh ? '已复制' : 'Copied'
  const bindOptions = [
    { value: 'loopback', label: zh ? '仅本机与 SSH 隧道（推荐）' : 'Local and SSH tunnels (recommended)' },
    { value: 'lan', label: zh ? '局域网 / Tailscale' : 'LAN / Tailscale' },
  ]
  const lanTlsPairingUrls = network.lanTlsUrls ?? []
  const lanPairingUrls = config.bindMode === 'lan' ? network.lanUrls : []
  const tailscaleHttpsUrl = tailscale?.httpsUrl ?? ''
  const defaultLanTlsUrl = lanTlsPairingUrls[0] ?? ''
  const effectivePreferredBase = preferredBase ?? (tailscaleHttpsUrl || defaultLanTlsUrl || '')
  const mobile = effectivePreferredBase === 'mobile'
  const isLanTlsSelected = lanTlsPairingUrls.includes(effectivePreferredBase)
  const selectedBase =
    mobile ||
    (tailscaleHttpsUrl && effectivePreferredBase === tailscaleHttpsUrl) ||
    isLanTlsSelected ||
    lanPairingUrls.includes(effectivePreferredBase) ||
    effectivePreferredBase === network.localUrl
      ? effectivePreferredBase
      : ''
  const pairingBase = mobile ? mobilePairingAddress(mobileAddress) : selectedBase
  const pairingScope = JSON.stringify([config.bindMode, config.port, snapshot.masterTokenMasked, selectedBase, pairingBase || lanPairingUrls[0] || network.localUrl, network.tlsFingerprint ?? ''])
  const activePairing = pairing?.scope === pairingScope ? pairing.info : null
  const dateTime = new Intl.DateTimeFormat(zh ? 'zh-CN' : 'en', { dateStyle: 'medium', timeStyle: 'short' })
  const expiryTime = new Intl.DateTimeFormat(zh ? 'zh-CN' : 'en', { timeStyle: 'medium' })
  const onlineCount = snapshot.sessions.filter(item => item.online).length

  async function updateConfig(patch: Partial<RemoteWebConfig>) {
    setSnapshot(await remoteWebUpdateConfig({ ...config, ...patch }))
  }

  return (
    <div className="space-y-4">
      <OperationNotice tone="success" duration={1800} message={copiedKey ? (zh ? '已复制到剪贴板' : 'Copied to clipboard') : null} />

      {/* 1. 服务总览卡片：一眼看懂运行态、连接数与主开关 */}
      <section className="rounded-xl border border-[var(--border)] bg-[var(--theme-surface-soft)] p-4">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex min-w-0 flex-1 basis-64 items-start gap-3">
            <div
              className={`mt-0.5 grid size-9 shrink-0 place-items-center rounded-lg border ${
                snapshot.running
                  ? 'border-[var(--success)]/25 bg-[var(--success-soft)] text-[var(--success)]'
                  : 'border-[var(--border)] bg-[var(--bg)] text-[var(--text-muted)]'
              }`}
              aria-hidden="true"
            >
              <DeviceGlyph size={23} />
            </div>
            <div className="min-w-0 space-y-1">
              <div role="status" className="flex flex-wrap items-center gap-2">
                <span className="text-[14px] font-semibold text-[var(--text)]">{enableLabel}</span>
                <StatusBadge active={snapshot.running}>
                  {snapshot.running ? (zh ? '运行中' : 'Running') : (zh ? '已停止' : 'Stopped')}
                </StatusBadge>
              </div>
              <div className="flex flex-wrap items-center gap-x-2.5 gap-y-1 text-xs text-[var(--text-muted)]">
                {snapshot.running ? (
                  <>
                    {snapshot.boundAddr && (
                      <code className="rounded bg-[var(--bg)] px-1.5 py-0.5 font-mono text-[11.5px] text-[var(--text)]">
                        {snapshot.boundAddr}
                      </code>
                    )}
                    <span>
                      {zh ? `${snapshot.activeWsCount} 个 WebSocket 连接` : `${snapshot.activeWsCount} WebSocket connections`}
                    </span>
                    <span className="text-[var(--text-faint)]">·</span>
                    <span>{zh ? '关闭主窗口后网关会保持后台在线' : 'Stays active when the main window closes'}</span>
                  </>
                ) : (
                  <span>
                    {zh
                      ? '允许已配对的手机、平板或电脑通过浏览器使用本机对话与工具。'
                      : 'Turn on to securely control chats and tools from a phone, tablet, or another browser.'}
                  </span>
                )}
              </div>
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-2.5">
            {config.enabled && !snapshot.running && (
              <Button size="sm" disabled={busy} onClick={() => void run(() => updateConfig({}))}>
                {zh ? '启动服务' : 'Start service'}
              </Button>
            )}
            <Toggle
              checked={config.enabled}
              ariaLabel={enableLabel}
              disabled={busy}
              onChange={enabled => void run(() => updateConfig({ enabled }))}
            />
          </div>
        </div>

        {snapshot.lastError && (
          <p role="alert" className="mt-3 wrap-anywhere rounded-lg bg-danger-soft px-3 py-2 text-xs text-danger">
            {snapshot.lastError}
          </p>
        )}
      </section>

      {/* 2. 手机快速配对前置：扫码即连 */}
      <SettingsGroup title={zh ? '快速配对（手机 / 浏览器）' : 'Quick pairing (Phone / Browser)'}>
        {!mobile && config.bindMode === 'loopback' && network.lanUrls.length > 0 && (
          <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--theme-surface-border)] py-3 text-xs text-[var(--text-muted)]">
            <span>
              {zh
                ? '当前仅允许本机或 SSH 访问。要让同一 Wi-Fi 下的浏览器直连，请开启局域网访问。'
                : 'Currently local/SSH only. Switch to LAN / Tailscale for browser access on the same Wi-Fi.'}
            </span>
            <Button size="sm" disabled={busy} onClick={() => void run(() => updateConfig({ bindMode: 'lan' }))}>
              {zh ? '切换为局域网直连' : 'Switch to LAN'}
            </Button>
          </div>
        )}

        <SettingRow
          stack
          label={zh ? '一次性配对' : 'One-time pairing'}
          description={mobile
            ? (zh ? '填写手机可访问、证书受信任的 HTTPS 反向代理地址，需支持 WebSocket。' : 'Use a trusted HTTPS reverse proxy reachable from your phone with WebSocket support.')
            : tailscaleHttpsUrl && selectedBase === tailscaleHttpsUrl
              ? (zh ? 'Tailscale HTTPS 具备受信任证书，Kivio Mobile（iOS / Android）、桌面端与浏览器均可直接扫码直连，不经过云端中继。' : 'Tailscale HTTPS uses a trusted certificate and works directly for Kivio Mobile, Desktop, and browsers without a cloud relay.')
              : isLanTlsSelected
                ? (zh ? '局域网 HTTPS 二维码内嵌本机证书指纹，同一 Wi-Fi 下的 Kivio Mobile（iOS / Android）与桌面端扫码即可加密直连，无需 Tailscale 或云端中继。' : 'LAN HTTPS QR embeds this host certificate fingerprint so Kivio Mobile and Desktop on the same Wi-Fi connect directly over encrypted TLS without Tailscale or a cloud relay.')
                : (zh ? 'HTTP 二维码仅供浏览器或桌面直连使用。Kivio Mobile 推荐登录同一 Kivio Link 账号，或开启下方 Tailscale HTTPS 后直接扫码。' : 'HTTP codes are for browsers and desktop direct pairing. For Kivio Mobile, sign in to Kivio Link or enable Tailscale HTTPS below to scan directly.')}
        >
          <div className="flex flex-wrap items-center gap-2">
            <Select
              className="w-60 max-w-full"
              ariaLabel={pairingLabel}
              disabled={busy}
              value={selectedBase}
              onChange={value => { setPreferredBase(value); setPairing(null) }}
              options={[
                { value: '', label: zh ? '浏览器 · 自动选择地址' : 'Browser · Automatic address' },
                ...(tailscaleHttpsUrl
                  ? [{ value: tailscaleHttpsUrl, label: `Tailscale HTTPS · ${tailscaleHttpsUrl}` }]
                  : []),
                ...lanTlsPairingUrls.map(url => ({
                  value: url,
                  label: `${zh ? '局域网 HTTPS（手机与电脑直连）' : 'LAN HTTPS (Mobile & Desktop)'} · ${url}`,
                })),
                ...lanPairingUrls.map(url => ({ value: url, label: url })),
                { value: network.localUrl, label: `${zh ? '本机 / SSH' : 'Local / SSH'} · ${network.localUrl}` },
                { value: 'mobile', label: 'Kivio Mobile · HTTPS' },
              ]}
            />
            {mobile && (
              <Input
                className="w-60 max-w-full"
                aria-label={zh ? '手机直连 HTTPS 地址' : 'Mobile HTTPS address'}
                aria-invalid={!!mobileAddress && !pairingBase || undefined}
                value={mobileAddress}
                placeholder="https://host.example/kivio"
                onChange={value => { setMobileAddress(value); setPairing(null) }}
                disabled={busy}
              />
            )}
            <Button
              variant="primary"
              disabled={busy || (mobile && !pairingBase)}
              onClick={() => void run(async () => {
                const info = await remoteWebCreatePairing(pairingBase || undefined)
                setNowMs(Date.now())
                setPairing({ info, scope: pairingScope })
              })}
            >
              {activePairing ? <RefreshCw size={14} aria-hidden="true" /> : <QrCode size={14} aria-hidden="true" />}
              {zh ? '生成配对二维码（5 分钟）' : 'Generate Pairing QR (5 min)'}
            </Button>
          </div>

          {activePairing && (
            <div className="mt-3 flex flex-wrap items-center gap-4 rounded-xl border border-[var(--border)] bg-[var(--theme-surface-soft)] p-3.5">
              <div className="shrink-0 rounded-lg border border-[var(--border)] bg-white p-2 shadow-2xs">
                <img
                  className="size-36 block"
                  width={144}
                  height={144}
                  alt={zh ? '配对二维码' : 'Pairing QR code'}
                  src={`data:image/svg+xml,${encodeURIComponent(activePairing.qrSvg)}`}
                />
              </div>
              <div className="min-w-0 grow basis-56 space-y-2.5">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="text-xs text-[var(--text-muted)]">{zh ? '配对码' : 'Pairing code'}</span>
                  <code className="rounded-md border border-[var(--border)] bg-[var(--bg)] px-2 py-0.5 font-mono text-xs font-semibold text-[var(--text)]">
                    {activePairing.code}
                  </code>
                  <span className="rounded-full bg-[var(--bg-pill)] px-2 py-0.5 font-mono text-[11px] text-[var(--text-muted)]">
                    {formatCountdown(activePairing.expiresAt - nowMs)}
                  </span>
                </div>
                <p className="kv-row-desc">
                  {zh ? '到期时间' : 'Expires at'}{' '}
                  <time dateTime={new Date(activePairing.expiresAt).toISOString()}>
                    {expiryTime.format(activePairing.expiresAt)}
                  </time>
                </p>
                <CopyValue
                  value={activePairing.pairingUrl}
                  copyLabel={zh ? '复制配对链接' : 'Copy Pairing Link'}
                  copiedLabel={copiedText}
                  recentlyCopied={copiedKey === 'pairing-url'}
                  disabled={busy}
                  onCopy={() => void run(() => copy('pairing-url', activePairing.pairingUrl))}
                />
              </div>
            </div>
          )}
        </SettingRow>
      </SettingsGroup>

      {/* 2.5 Tailscale HTTPS 加密直连（自动发现与手机免中继扫码） */}
      {tailscale && (
        <SettingsGroup title={zh ? 'Tailscale 加密直连（推荐跨网与手机）' : 'Tailscale encrypted direct (Recommended)'}>
          <SettingRow
            label={
              <span className="flex flex-wrap items-center gap-2">
                <ShieldCheck size={14} className="text-[var(--text-muted)]" aria-hidden="true" />
                <span>Tailscale HTTPS</span>
                <StatusBadge active={tailscale.running && Boolean(tailscale.httpsUrl)}>
                  {!tailscale.installed
                    ? (zh ? '未安装' : 'Not installed')
                    : !tailscale.running
                      ? (zh ? '未运行' : 'Not running')
                      : tailscale.httpsUrl
                        ? (zh ? 'HTTPS 已就绪' : 'HTTPS ready')
                        : (zh ? '已在线 · 未开启 HTTPS' : 'Online · HTTPS off')}
                </StatusBadge>
              </span>
            }
            description={
              !tailscale.installed
                ? (zh
                  ? '在多台电脑与手机安装 Tailscale 后，可在不暴露局域网明文端口的前提下获得免费受信任 HTTPS 与跨网点对点直连。'
                  : 'Install Tailscale on your devices to get trusted HTTPS and peer-to-peer direct connections without exposing plaintext LAN ports.')
                : !tailscale.running
                  ? (tailscale.detail || (zh ? '请先启动并登录本机 Tailscale，再点击刷新。' : 'Start and sign in to Tailscale on this device, then refresh.'))
                  : tailscale.httpsUrl
                    ? (zh
                      ? `已绑定 ${tailscale.selfDnsName ?? tailscale.httpsUrl}${tailscale.tailscaleIps[0] ? ` · ${tailscale.tailscaleIps[0]}` : ''}，可在上方配对地址选择 Tailscale HTTPS 给手机/电脑扫码直连。`
                      : `Active on ${tailscale.selfDnsName ?? tailscale.httpsUrl}${tailscale.tailscaleIps[0] ? ` · ${tailscale.tailscaleIps[0]}` : ''}. Pick Tailscale HTTPS above for direct Mobile/Desktop QR pairing.`)
                    : (zh
                      ? `本机已接入 Tailnet${tailscale.tailscaleIps[0] ? ` · ${tailscale.tailscaleIps[0]}` : ''}。开启 Tailscale Serve 可在仅监听本机回环的情况下签发受信任 HTTPS，供手机与跨网电脑直连。`
                      : `Connected to your Tailnet${tailscale.tailscaleIps[0] ? ` · ${tailscale.tailscaleIps[0]}` : ''}. Enable Tailscale Serve to expose trusted HTTPS from loopback for Mobile and cross-network direct access.`)
            }
          >
            <div className="flex flex-wrap items-center gap-2">
              <Button size="sm" disabled={busy || tailscaleBusy} onClick={() => void refreshTailscale()}>
                <RefreshCw size={13} aria-hidden="true" />
                {zh ? '刷新状态' : 'Refresh'}
              </Button>
              {tailscale.running && (
                <Button
                  size="sm"
                  variant={tailscale.serveActive ? 'ghost' : 'primary'}
                  disabled={busy || tailscaleBusy}
                  onClick={() => void toggleTailscaleServe(!tailscale.serveActive)}
                >
                  {tailscale.serveActive
                    ? (zh ? '关闭 Tailscale HTTPS' : 'Disable Tailscale HTTPS')
                    : (zh ? '一键开启 Tailscale HTTPS' : 'Enable Tailscale HTTPS')}
                </Button>
              )}
            </div>
          </SettingRow>

          {tailscale.httpsUrl && (
            <SettingRow
              stack
              label={zh ? 'Tailscale HTTPS 地址' : 'Tailscale HTTPS URL'}
              description={zh ? '同一 Tailscale 网络下的手机（Kivio Mobile）与电脑可直接通过此 HTTPS 地址连接。' : 'Reachable directly from Kivio Mobile and Desktop on the same Tailnet.'}
            >
              <CopyValue
                value={tailscale.httpsUrl}
                copyLabel={zh ? '复制地址' : 'Copy URL'}
                copiedLabel={copiedText}
                recentlyCopied={copiedKey === 'ts-https'}
                disabled={busy}
                onCopy={() => void run(() => copy('ts-https', tailscale.httpsUrl!))}
              />
            </SettingRow>
          )}

          {tailscale.running && !tailscale.serveActive && tailscale.serveCommand && (
            <SettingRow
              stack
              label={zh ? '手动配置命令（选填）' : 'Manual CLI command (optional)'}
              description={zh ? '若首次开启需在 Tailscale 控制台启用 HTTPS 证书，也可在终端运行以下命令查看引导链接。' : 'If HTTPS certificates are not yet enabled in your Tailscale admin console, run this command in a terminal to see the enablement link.'}
            >
              <CopyValue
                value={tailscale.serveCommand}
                copyLabel={zh ? '复制命令' : 'Copy command'}
                copiedLabel={copiedText}
                recentlyCopied={copiedKey === 'ts-serve-cmd'}
                disabled={busy}
                onCopy={() => void run(() => copy('ts-serve-cmd', tailscale.serveCommand!))}
              />
            </SettingRow>
          )}
        </SettingsGroup>
      )}

      {/* 3. 网络与绑定配置 */}
      <SettingsGroup title={zh ? '服务与绑定' : 'Service and binding'}>
        <SettingRow
          label={bindLabel}
          description={config.bindMode === 'loopback'
            ? (zh ? '监听 127.0.0.1，适用于本机和 SSH 端口转发。' : 'Listens on 127.0.0.1 for local access and SSH forwarding.')
            : (zh ? '监听 0.0.0.0，允许同一 Wi-Fi 局域网与 Tailscale 设备直连。' : 'Listens on 0.0.0.0 for LAN and Tailscale connections.')}
        >
          <Select
            className="w-60 max-w-full"
            ariaLabel={bindLabel}
            options={bindOptions}
            value={config.bindMode}
            disabled={busy}
            onChange={bindMode => {
              if ((bindMode === 'loopback' || bindMode === 'lan') && bindMode !== config.bindMode) {
                void run(() => updateConfig({ bindMode }))
              }
            }}
          />
        </SettingRow>
        {config.bindMode === 'lan' && (
          <div
            role="note"
            className="flex items-start gap-2 rounded-lg border border-warning/30 bg-warning/10 px-3 py-2 text-xs text-warning"
          >
            <AlertTriangle size={14} className="mt-0.5 shrink-0" aria-hidden="true" />
            <span>
              {zh
                ? '安全提示：0.0.0.0 会以明文 HTTP 在局域网暴露服务，且已登录的远程网页会话可查看与修改应用设置（含模型密钥）。请仅在可信网络中使用，并优先通过 Tailscale、HTTPS 反向代理或 SSH 隧道加密访问。'
                : 'Security notice: 0.0.0.0 serves plaintext HTTP on your local network, and signed-in Remote Web sessions can view and edit app settings (including provider keys). Use only on trusted networks and prefer Tailscale, an HTTPS reverse proxy, or an SSH tunnel.'}
            </span>
          </div>
        )}
        <SettingRow label={portLabel} description={zh ? '默认端口 3773（1024–65535）' : 'Default port 3773 (1024–65535)'}>
          <form
            noValidate
            onSubmit={event => {
              event.preventDefault()
              if (portInvalid || port === config.port) return
              void run(async () => { await updateConfig({ port }); setPortDraft(null) })
            }}
            className="flex flex-col gap-1"
          >
            <div className="flex items-center gap-2">
              <Input
                className="w-24"
                aria-label={portLabel}
                aria-invalid={portInvalid || undefined}
                aria-describedby={portInvalid ? portErrorId : undefined}
                value={portValue}
                onChange={setPortDraft}
                type="number"
                min={1024}
                max={65535}
                disabled={busy}
              />
              <Button type="submit" variant="primary" disabled={busy || portInvalid || port === config.port}>
                {zh ? '应用端口' : 'Apply port'}
              </Button>
            </div>
            {portInvalid && (
              <p className="kv-inline-error" id={portErrorId} role="alert">
                {zh ? '请输入 1024–65535 之间的整数。' : 'Enter a whole number from 1024 to 65535.'}
              </p>
            )}
          </form>
        </SettingRow>
        <SettingRow
          label={autoStartLabel}
          description={zh ? '每次打开桌面应用时自动启动远程网页网关。' : 'Start the Remote Web gateway automatically when the desktop app opens.'}
        >
          <Toggle
            checked={config.autoStart}
            ariaLabel={autoStartLabel}
            disabled={busy}
            onChange={autoStart => void run(() => updateConfig({ autoStart }))}
          />
        </SettingRow>
      </SettingsGroup>

      {/* 4. 访问地址与 SSH 隧道 */}
      <SettingsGroup title={zh ? 'SSH 隧道与访问地址' : 'SSH tunnel and access URLs'}>
        {(config.bindMode === 'lan' || network.lanUrls.length > 0) && (
          <SettingRow
            stack
            label={
              <span className="inline-flex items-center gap-1.5">
                <Wifi size={14} className="text-[var(--text-muted)]" aria-hidden="true" />
                {zh ? '局域网 / Tailscale 地址' : 'LAN / Tailscale URLs'}
              </span>
            }
            description={config.bindMode === 'loopback'
              ? (zh ? '直连需要切换到局域网 / Tailscale 绑定。' : 'Direct access requires LAN / Tailscale binding.')
              : (zh ? '手机或平板连接同一 Wi-Fi / Tailscale 后，在浏览器直接打开以下地址。' : 'Open any URL below from a phone or tablet on the same Wi-Fi or Tailscale network.')}
          >
            <div className="space-y-2">
              {network.lanUrls.map(url => (
                <CopyValue
                  key={url}
                  value={url}
                  copyLabel={zh ? '复制地址' : 'Copy URL'}
                  copiedLabel={copiedText}
                  recentlyCopied={copiedKey === `lan:${url}`}
                  disabled={busy}
                  onCopy={() => void run(() => copy(`lan:${url}`, url))}
                />
              ))}
              {network.lanUrls.length === 0 && (
                <p className="kv-row-desc">{zh ? '未检测到可用地址。' : 'No addresses detected.'}</p>
              )}
            </div>
          </SettingRow>
        )}

        <SettingRow
          stack
          label={
            <span className="inline-flex items-center gap-1.5">
              <Terminal size={14} className="text-[var(--text-muted)]" aria-hidden="true" />
              {zh ? 'SSH 隧道命令' : 'SSH tunnel command'}
            </span>
          }
          description={zh
            ? '在要访问本机的远端电脑上运行此命令，然后打开下面的本机地址。'
            : 'Run this command on the device you are connecting from, then open the local URL below.'}
        >
          <CopyValue
            value={network.sshCommand}
            copyLabel={zh ? '复制命令' : 'Copy command'}
            copiedLabel={copiedText}
            recentlyCopied={copiedKey === 'ssh-cmd'}
            disabled={busy}
            onCopy={() => void run(() => copy('ssh-cmd', network.sshCommand))}
          />
        </SettingRow>

        <SettingRow
          stack
          label={
            <span className="inline-flex items-center gap-1.5">
              <DeviceGlyph kind="PrimaryLocal" size={16} />
              {zh ? '本机与 SSH 隧道地址' : 'Local and SSH tunnel URL'}
            </span>
          }
        >
          <CopyValue
            value={network.localUrl}
            copyLabel={zh ? '复制地址' : 'Copy URL'}
            copiedLabel={copiedText}
            recentlyCopied={copiedKey === 'local-url'}
            disabled={busy}
            onCopy={() => void run(() => copy('local-url', network.localUrl))}
          />
        </SettingRow>

        <SettingRow label={hostLabel} description={zh ? '留空时自动选用本机的 SSH 目标。' : 'Leave blank to use the detected SSH destination.'}>
          <form
            onSubmit={event => {
              event.preventDefault()
              if (hostHint.trim() === config.sshHostHint) return
              void run(async () => { await updateConfig({ sshHostHint: hostHint }); setHostDraft(null) })
            }}
            className="flex min-w-0 flex-wrap items-center gap-2"
          >
            <Input
              className="w-44 max-w-full"
              aria-label={hostLabel}
              value={hostHint}
              onChange={setHostDraft}
              mono
              placeholder="my-mac"
              autoComplete="off"
              spellCheck={false}
              disabled={busy}
            />
            <Button type="submit" disabled={busy || hostHint.trim() === config.sshHostHint}>
              {zh ? '保存主机' : 'Save host'}
            </Button>
          </form>
        </SettingRow>
      </SettingsGroup>

      {/* 5. 已连接设备 */}
      <SettingsGroup
        title={
          snapshot.sessions.length > 0
            ? (zh ? `已连接设备 · ${onlineCount}/${snapshot.sessions.length} 在线` : `Connected devices · ${onlineCount}/${snapshot.sessions.length} online`)
            : (zh ? '已连接设备' : 'Connected devices')
        }
      >
        {snapshot.sessions.length === 0 && (
          <div className="kv-group-empty">
            <DeviceGlyph size={22} />
            <p>{zh ? '还没有设备配对。' : 'No devices have paired yet.'}</p>
          </div>
        )}
        {snapshot.sessions.map(session => (
          <SettingRow
            key={session.sessionId}
            label={
              <span className="flex min-w-0 items-center gap-2 whitespace-nowrap">
                <DeviceGlyph size={17} />
                <span className="min-w-0 truncate font-medium" title={session.deviceLabel}>{session.deviceLabel}</span>
                <span className="shrink-0">
                  <StatusBadge active={session.online}>
                    {session.online ? (zh ? '在线' : 'Online') : (zh ? '离线' : 'Offline')}
                  </StatusBadge>
                </span>
              </span>
            }
            description={[
              session.remoteAddr,
              `${zh ? '最近活跃' : 'Last active'} ${dateTime.format(session.lastSeenAt)}`,
              `${zh ? '到期' : 'Expires'} ${dateTime.format(session.expiresAt)}`,
            ].join(' · ')}
          >
            <Button
              size="sm"
              variant="danger"
              disabled={busy}
              aria-label={zh ? `踢出 ${session.deviceLabel}` : `Revoke ${session.deviceLabel}`}
              onClick={() => void run(async () => setSnapshot(await remoteWebRevokeSession(session.sessionId)))}
            >
              {zh ? '踢出' : 'Revoke'}
            </Button>
          </SettingRow>
        ))}
      </SettingsGroup>

      {/* 6. 主访问口令与安全操作 */}
      <SettingsGroup title={zh ? '安全与主访问口令' : 'Security and master token'}>
        <SettingRow
          stack
          label={
            <span className="inline-flex items-center gap-1.5">
              <KeyRound size={14} className="text-[var(--text-muted)]" aria-hidden="true" />
              {zh ? '主访问口令' : 'Master access token'}
            </span>
          }
          description={zh
            ? '仅在无法扫码时用于手动登录；重置后当前所有已登录设备会立即下线。'
            : 'Used for manual sign-in when QR pairing is unavailable. Resetting immediately signs out all devices.'}
        >
          <div className="flex flex-wrap items-center gap-2 rounded-lg border border-[var(--border)] bg-[var(--bg-input-subtle)] px-3 py-2">
            <code className="mr-auto bg-transparent p-0 font-mono text-xs text-[var(--text)]">
              {snapshot.masterTokenMasked}
            </code>
            <Button
              size="sm"
              disabled={busy}
              onClick={() => void run(async () => {
                await remoteWebCopyMasterToken()
                setCopiedKey('master-token')
              })}
            >
              {copiedKey === 'master-token' ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
              {zh ? '复制口令' : 'Copy Token'}
            </Button>
            <Button
              size="sm"
              variant="danger"
              disabled={busy}
              onClick={() => void run(async () => {
                if (!await confirmDialog({
                  title: resetLabel,
                  message: zh
                    ? '当前口令和配对链接将失效，所有设备都需要重新登录。'
                    : 'This invalidates the current token and pairing links. All devices will need to sign in again.',
                  confirmLabel: resetLabel,
                  danger: true,
                })) return
                setSnapshot(await remoteWebResetMasterToken())
                setPairing(null)
              })}
            >
              {resetLabel}
            </Button>
          </div>
        </SettingRow>
      </SettingsGroup>
    </div>
  )
}
