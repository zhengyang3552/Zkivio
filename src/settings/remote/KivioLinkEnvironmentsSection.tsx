import { useRemoteWebSession } from '../../components/remoteWebSession'
import { useEffect, useState, useSyncExternalStore, type FormEvent } from 'react'
import { environmentCapabilities, subscribeEnvironmentCapabilities } from '../../api/environmentView'
import {
  ArrowDown,
  ArrowUp,
  Check,
  Cloud,
  Copy,
  GripVertical,
  ChevronRight,
  Link2,
  Network,
  Plus,
  RefreshCw,
  Server,
  ShieldCheck,
  Terminal,
  Trash2,
  Wifi,
  X,
} from 'lucide-react'
import {
  DEFAULT_KIVIO_LINK_PUBLIC_URL,
  desktopDirectDiscoveryApi,
  desktopPreviewTunnelApi,
  hostKivioLinkApi,
  kivioLinkCloudApi,
  KivioLinkHttpError,
  normalizeTlsFingerprint,
  safeIsTauriRuntime,
  type DesktopPreviewTunnelInfo,
  type DiscoveredNearbyDevice,
  type KivioLinkHostRequest,
  type KivioLinkHostSnapshot,
} from '../../api/environmentContracts'
import { api } from '../../api/tauri'
import { MachineGlyph } from '../../components/DeviceGlyph'
import { deviceLabels } from '../../components/deviceLabels'
import { Button, IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import type { Lang } from '../../components/i18n'
import {
  canRemoveRoute,
  ConnectionDiagnosisPanel,
  connectionRouteAddress,
  connectionRouteId,
  connectionRouteLabelText,
  connectionRoutes,
  getSharedEnvironmentRegistry,
  hasKivioLinkRoute,
  isRelayLearnedRoute,
  joinBaseUrlPath,
  parsePairingInput,
  pendingRouteOrder,
  presentConnectionDiagnosis,
  routeWsBaseUrl,
  toWebSocketBaseUrl,
  useEnvironmentRuntimeSnapshot,
  usePeerLinkAutoSyncStatuses,
  type ConnectionCatalogEntry,
} from '../../environment-runtime/public/index'
import { SettingRow, SettingsGroup } from '../components'
import { KivioLinkSignIn } from './KivioLinkSignIn'
import { Input, Select, Toggle } from '../public/controls'

function summarizeHostError(raw: string | null | undefined, zh: boolean): string {
  if (!raw) return ''
  const firstLine = raw.split(/\r?\n/u).find((line) => line.trim())?.trim() ?? ''
  if (firstLine === 'environment_unlinked' || firstLine.startsWith('environment_unlinked')) {
    return zh
      ? '本机在云端的绑定已失效，请重新关联账号'
      : 'This device was unlinked from Kivio Link. Link it again to restore remote access.'
  }
  return firstLine.length > 180 ? `${firstLine.slice(0, 177)}…` : firstLine
}

function isAccountMismatchError(err: unknown): boolean {
  const msg = err instanceof Error ? err.message : String(err)
  return (
    (err instanceof KivioLinkHttpError &&
      (err.status === 409 ||
        err.code === 'account_mismatch' ||
        err.reason === 'account_mismatch')) ||
    /409|account_mismatch/i.test(msg)
  )
}

function formatHostSwitchError(
  err: unknown,
  hostSnap: KivioLinkHostSnapshot | null,
  zh: boolean,
): string {
  if (isAccountMismatchError(err)) {
    const prev =
      hostSnap?.linkedEmail ||
      hostSnap?.cloudUserId ||
      (zh ? '原账号' : 'the previous account')
    return zh
      ? `本机仍绑定在原账号 ${prev}，请先登录原账号解绑一次，或更新 Kivio Link 服务后再试。`
      : `This device is still bound to the previous account ${prev}. Sign into that account once to unlink, or update Kivio Link service and retry.`
  }
  return err instanceof Error ? err.message : String(err)
}

function PillBadge({ active, children }: { active: boolean; children: string }) {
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

export function KivioLinkEnvironmentsSection({ lang }: { lang: Lang }) {
  const zh = lang === 'zh'
  const webSession = useRemoteWebSession(lang)
  const envCapabilities = useSyncExternalStore(
    subscribeEnvironmentCapabilities,
    environmentCapabilities,
    environmentCapabilities,
  )
  const isDesktop = safeIsTauriRuntime()
  const registry = getSharedEnvironmentRegistry()
  const runtime = useEnvironmentRuntimeSnapshot(registry)
  const peerAutoSyncStatuses = usePeerLinkAutoSyncStatuses()
  const displayName = deviceLabels(runtime.entries)
  const expired = runtime.cloudStatus === 'expired'
  const offline = runtime.cloudStatus === 'offline'
  const unavailable = runtime.cloudStatus === 'unavailable'

  const [busy, setBusy] = useState(false)
  const [hostSnap, setHostSnap] = useState<KivioLinkHostSnapshot | null>(null)
  const [hostLabelDraft, setHostLabelDraft] = useState<string | null>(null)
  const [hostSwitchError, setHostSwitchError] = useState<string | null>(null)
  const [hostRequests, setHostRequests] = useState<KivioLinkHostRequest[]>([])
  const [manualDeviceCode, setManualDeviceCode] = useState('')

  const [addMode, setAddMode] = useState<'none' | 'direct' | 'ssh'>('none')
  const [directInput, setDirectInput] = useState('')
  const [directCode, setDirectCode] = useState('')
  const [directTlsFingerprint, setDirectTlsFingerprint] = useState<string | undefined>(undefined)
  const [nearbyDevices, setNearbyDevices] = useState<DiscoveredNearbyDevice[]>([])
  const [nearbyScanning, setNearbyScanning] = useState(false)
  const [nearbyScannedOnce, setNearbyScannedOnce] = useState(false)
  const [sshAlias, setSshAlias] = useState('')
  const [sshHostname, setSshHostname] = useState('')
  const [sshUsername, setSshUsername] = useState('')
  const [sshPort, setSshPort] = useState('22')

  const [draggingRoute, setDraggingRoute] = useState<{ envId: string; routeId: string } | null>(null)
  const [deviceDetails, setDeviceDetails] = useState<Record<string, boolean>>({})
  const [pendingOrders, setPendingOrders] = useState<Record<string, ReadonlyArray<string>>>({})

  const [tunnels, setTunnels] = useState<DesktopPreviewTunnelInfo[]>([])
  const [tunnelEnvId, setTunnelEnvId] = useState('')
  const [tunnelRemotePort, setTunnelRemotePort] = useState('3000')
  const [copiedTunnelId, setCopiedTunnelId] = useState<string | null>(null)

  useEffect(() => {
    if (!isDesktop) return
    let active = true
    let receivedUpdate = false
    let unsub: (() => void) | undefined
    void hostKivioLinkApi
      .subscribeChanged((next) => {
        receivedUpdate = true
        if (active) setHostSnap(next)
      })
      .then((fn) => {
        if (active) unsub = fn
        else fn()
      })
      .catch(() => {})
    void hostKivioLinkApi
      .snapshot()
      .then((next) => {
        if (active && !receivedUpdate) setHostSnap(next)
      })
      .catch(() => {})
    void desktopPreviewTunnelApi
      .list()
      .then((list) => {
        if (active) setTunnels(list)
      })
      .catch(() => {})
    return () => {
      active = false
      unsub?.()
    }
  }, [isDesktop])

  useEffect(() => {
    setHostSwitchError(null)
  }, [runtime.cloudUser?.id, hostSnap?.cloudUserId])

  useEffect(() => {
    if (!runtime.cloudUser || expired || offline) {
      setHostRequests([])
      return
    }
    let active = true
    void registry.withCloudAccess(accessToken =>
      kivioLinkCloudApi.listHostRequests({ relayUrl: runtime.cloudRelayUrl, accessToken }))
      .then((list) => {
        if (active) {
          setHostRequests(list.filter((item) => item.status === 'pending'))
        }
      })
      .catch(() => {})
    return () => {
      active = false
    }
  }, [registry, runtime.cloudRelayUrl, runtime.cloudUser, expired, offline])

  useEffect(() => {
    if (addMode !== 'direct' || !isDesktop) return
    let active = true
    setNearbyScanning(true)
    void desktopDirectDiscoveryApi
      .discoverNearby()
      .then((list) => {
        if (!active) return
        setNearbyDevices(list)
        setNearbyScannedOnce(true)
      })
      .catch(() => {
        if (active) setNearbyScannedOnce(true)
      })
      .finally(() => {
        if (active) setNearbyScanning(false)
      })
    return () => {
      active = false
    }
  }, [addMode, isDesktop])

  async function scanNearbyDevices() {
    if (!isDesktop || nearbyScanning) return
    setNearbyScanning(true)
    try {
      const list = await desktopDirectDiscoveryApi.discoverNearby()
      setNearbyDevices(list)
      setNearbyScannedOnce(true)
    } catch (err) {
      notifyError(err instanceof Error ? err.message : String(err))
    } finally {
      setNearbyScanning(false)
    }
  }

  async function runAction(task: () => Promise<void>) {
    if (busy) return
    setBusy(true)
    try {
      await task()
    } catch (err) {
      notifyError(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  async function handleAddDirect(e: FormEvent) {
    e.preventDefault()
    const parsed = parsePairingInput(directInput)
    const hostUrl = parsed?.hostUrl ?? directInput.trim()
    const code = parsed?.secret ?? directCode.trim()
    const tlsFingerprint = parsed?.tlsFingerprint ?? directTlsFingerprint
    if (!hostUrl || !code) return
    await runAction(async () => {
      await registry.pairDirectEnvironment({
        httpBaseUrl: hostUrl,
        pairingCode: code,
        ...(tlsFingerprint ? { tlsFingerprint } : {}),
      })
      setDirectInput('')
      setDirectCode('')
      setDirectTlsFingerprint(undefined)
      setAddMode('none')
    })
  }

  async function handleAddSsh(e: FormEvent) {
    e.preventDefault()
    if (!sshHostname.trim()) return
    const portNum = Number(sshPort) || 22
    await runAction(async () => {
      await registry.addSshEnvironment({
        alias: sshAlias.trim() || sshHostname.trim(),
        hostname: sshHostname.trim(),
        username: sshUsername.trim() || undefined,
        port: portNum,
      })
      setSshAlias('')
      setSshHostname('')
      setSshUsername('')
      setSshPort('22')
      setAddMode('none')
    })
  }

  async function handleMoveRoute(entry: ConnectionCatalogEntry, fromIndex: number, toIndex: number) {
    const envId = entry.target.environmentId
    const currentRoutes = connectionRoutes(entry)
    if (toIndex < 0 || toIndex >= currentRoutes.length || fromIndex === toIndex) return
    const ids = currentRoutes.map((r) => connectionRouteId(r.target))
    const [moved] = ids.splice(fromIndex, 1)
    if (!moved) return
    ids.splice(toIndex, 0, moved)
    await runAction(async () => {
      setPendingOrders((prev) => ({ ...prev, [envId]: ids }))
      try {
        await registry.reorderRoutes(envId, ids)
      } catch (err) {
        setPendingOrders((prev) => {
          const next = { ...prev }
          delete next[envId]
          return next
        })
        throw err
      }
    })
  }

  const otherCloudEnvironments = runtime.cloudEnvironments.filter(
    (env) => env.environmentId !== runtime.primaryLocalEnvironmentId,
  )
  const hiddenCloudEnvironments = runtime.hiddenCloudEnvironments
  const linkedCount = otherCloudEnvironments.length
  const linkedLabel =
    hiddenCloudEnvironments.length > 0
      ? zh
        ? `已发现 ${linkedCount} 台其他设备 · ${hiddenCloudEnvironments.length} 台已隐藏`
        : `${linkedCount} other ${linkedCount === 1 ? 'device' : 'devices'} on account · ${hiddenCloudEnvironments.length} hidden`
      : zh
        ? `已发现 ${linkedCount} 台其他设备`
        : `${linkedCount} other ${linkedCount === 1 ? 'device' : 'devices'} on account`
  const hostAccountMismatch = Boolean(
    runtime.cloudUser &&
      hostSnap?.linked &&
      hostSnap.cloudUserId &&
      hostSnap.cloudUserId !== runtime.cloudUser.id,
  )
  const hostUnlinked = Boolean(hostSnap?.lastError?.startsWith('environment_unlinked'))
  const showRelinkButton = Boolean(
    runtime.cloudUser &&
      !expired &&
      hostSnap &&
      !hostSnap.linked &&
      (hostSnap.config.enabled || hostUnlinked),
  )
  const hostLastErrorSummary = summarizeHostError(hostSnap?.lastError, zh)
  const savedHostLabel = hostSnap?.config.customLabel ?? hostSnap?.label ?? ''
  const hostLabelValue = hostLabelDraft ?? savedHostLabel
  const hostLabelDirty = hostLabelDraft !== null && hostLabelDraft.trim() !== savedHostLabel.trim()
  const hasCustomHostLabel = Boolean(hostSnap?.config.customLabel)
  const remoteEntries = runtime.entries.filter((e) => e.target.kind !== 'PrimaryLocal')
  const canPairDirect =
    isDesktop || (window.isSecureContext !== false && Boolean(globalThis.crypto?.subtle))

  async function refreshAllDevices() {
    await registry.refreshCloudEnvironments()
    if (runtime.cloudUser && !expired && !offline) {
      try {
        const list = await registry.withCloudAccess((accessToken) =>
          kivioLinkCloudApi.listHostRequests({ relayUrl: runtime.cloudRelayUrl, accessToken }),
        )
        setHostRequests(list.filter((item) => item.status === 'pending'))
      } catch {
        // Best-effort refresh of pending host requests
      }
    }
    if (isDesktop && runtime.cloudUser && !hostSnap?.linked && !hostSnap?.config.userDisabled) {
      await registry.reconcileLocalHostCloudBinding({ force: true })
      try {
        setHostSnap(await hostKivioLinkApi.snapshot())
      } catch {
        // Subscription event will still synchronize the snapshot if available.
      }
    }
  }

  async function switchLocalHostToCurrentAccount() {
    if (!runtime.cloudUser) return
    setHostSwitchError(null)
    try {
      const updated = await registry.switchLocalHostToCurrentAccount()
      if (updated) setHostSnap(updated)
      setHostSwitchError(null)
    } catch (err) {
      const formatted = formatHostSwitchError(err, hostSnap, zh)
      setHostSwitchError(formatted)
      notifyError(formatted)
    }
  }
  const webSessionDescription = webSession
    ? envCapabilities.sessionTier === 'session_basic'
      ? (zh
          ? `${webSession.label} · 局域网 Cookie 基础会话（宿主机开发与高级配置需改用 HTTPS/DPoP 或 Kivio Link 全权配对）`
          : `${webSession.label} · LAN Cookie basic session (privileged host development and configuration require HTTPS/DPoP or Kivio Link full-device pairing)`)
      : envCapabilities.sessionTier === 'owner_full_device'
        ? (zh ? `${webSession.label} · 全权设备会话 · DPoP` : `${webSession.label} · Full-device session · DPoP`)
        : envCapabilities.sessionTier === 'scoped'
          ? (zh ? `${webSession.label} · 受限权限会话` : `${webSession.label} · Scoped session`)
          : webSession.label
    : ''
  return (
    <div className="space-y-4">
      {webSession && (
        <SettingsGroup>
          <SettingRow
            label={zh ? '当前网页会话' : 'Current web session'}
            description={webSessionDescription}
          >
            <Button size="sm" disabled={webSession.busy} onClick={() => void webSession.signOut()}>
              {zh ? '退出远程会话' : 'Sign out of Remote Web'}
            </Button>
          </SettingRow>
          {webSession.error && <p role="alert" className="text-xs text-[var(--danger)]">{webSession.error}</p>}
        </SettingsGroup>
      )}
      <SettingsGroup title={isDesktop ? undefined : 'Kivio Link'}>
        {runtime.cloudUser ? (
          <>
            <SettingRow
              label={
                <span className="flex min-w-0 items-center gap-2 whitespace-nowrap">
                  <Cloud size={14} className="shrink-0 text-[var(--text-muted)]" aria-hidden="true" />
                  <span className="min-w-0 truncate font-medium" title={runtime.cloudUser.email}>{runtime.cloudUser.email}</span>
                  <span className="shrink-0">
                    <PillBadge active={!expired && !offline && !unavailable}>
                      {expired ? (zh ? '登录已过期' : 'Sign-in expired')
                        : offline ? (zh ? '本机离线' : 'Offline')
                          : unavailable ? (zh ? '同步失败' : 'Sync failed')
                            : (zh ? '已登录' : 'Signed in')}
                    </PillBadge>
                  </span>
                </span>
              }
              description={
                expired ? (zh ? '请重新登录以恢复设备连接。' : 'Sign in again to reconnect your devices.')
                  : offline ? (zh ? '网络恢复后将自动同步设备。' : 'Devices will sync when you are back online.')
                    : unavailable ? (zh ? '暂时无法更新设备列表，将自动重试。' : 'Could not sync devices. Retrying automatically.')
                      : runtime.cloudRelayUrl === DEFAULT_KIVIO_LINK_PUBLIC_URL ? linkedLabel
                        : `${linkedLabel} · ${runtime.cloudRelayUrl}`
              }
            >
              <div className="flex flex-wrap items-center gap-2">
                {!expired && (
                  <Button size="sm" disabled={busy || offline} onClick={() => void runAction(refreshAllDevices)}>
                    <RefreshCw size={13} aria-hidden="true" />
                    {zh ? '刷新设备' : 'Refresh'}
                  </Button>
                )}
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={busy}
                  onClick={() => void runAction(() => registry.signOutKivioLink())}
                >
                  {zh ? '退出登录' : 'Sign out'}
                </Button>
              </div>
            </SettingRow>

            {expired && (
              <div className="pb-3">
                <KivioLinkSignIn zh={zh} initialRelayUrl={runtime.cloudRelayUrl} disabled={busy} />
              </div>
            )}

            {/* Unattended `kivio link --for <email>` host requests */}
            {hostRequests.map((req) => (
              <SettingRow
                key={req.requestId}
                label={
                  <span className="flex flex-wrap items-center gap-2">
                    <Server size={14} className="text-[var(--text-muted)]" aria-hidden="true" />
                    <span>
                      {zh ? `主机绑定申请：${req.label}` : `Host link request: ${req.label}`}
                    </span>
                    {req.verificationCode && (
                      <code className="rounded border border-[var(--border)] bg-[var(--bg)] px-1.5 py-0.5 font-mono text-xs">
                        {req.verificationCode}
                      </code>
                    )}
                  </span>
                }
                description={
                  zh
                    ? '无头主机通过 kivio link --for 发起绑定申请，核对机器码一致后批准。'
                    : 'Unattended host requested linking via kivio link --for. Verify the code before approving.'
                }
              >
                <div className="flex items-center gap-2">
                  <Button
                    size="sm"
                    variant="primary"
                    disabled={busy}
                    onClick={() =>
                      void runAction(async () => {
                        await registry.withCloudAccess(accessToken => kivioLinkCloudApi.approveHostRequest({
                          relayUrl: runtime.cloudRelayUrl,
                          accessToken,
                          requestId: req.requestId,
                          hostKeyThumbprint: req.hostKeyThumbprint,
                        }))
                        setHostRequests((prev) =>
                          prev.filter((item) => item.requestId !== req.requestId),
                        )
                        await registry.refreshCloudEnvironments()
                      })
                    }
                  >
                    {zh ? '批准绑定' : 'Approve host'}
                  </Button>
                  <Button
                    size="sm"
                    disabled={busy}
                    onClick={() =>
                      void runAction(async () => {
                        await registry.withCloudAccess(accessToken => kivioLinkCloudApi.rejectHostRequest({
                          relayUrl: runtime.cloudRelayUrl,
                          accessToken,
                          requestId: req.requestId,
                        }))
                        setHostRequests((prev) =>
                          prev.filter((item) => item.requestId !== req.requestId),
                        )
                      })
                    }
                  >
                    {zh ? '拒绝' : 'Reject'}
                  </Button>
                </div>
              </SettingRow>
            ))}
          </>
        ) : (
          <div className="flex flex-wrap items-center justify-between gap-3 py-4">
            <div className="flex items-center gap-3">
              <span className="grid size-10 shrink-0 place-items-center rounded-xl bg-[var(--accent-soft)] text-[var(--accent)]">
                <Cloud size={21} aria-hidden="true" />
              </span>
              <div className="space-y-1">
                <div className="text-sm font-semibold">{zh ? '登录 Kivio Link' : 'Sign in to Kivio Link'}</div>
                <p className="text-xs text-[var(--text-muted)]">
                  {zh ? '登录后即可连接同一账号下的设备。' : 'Connect to other devices on your account.'}
                </p>
              </div>
            </div>
            <KivioLinkSignIn zh={zh} initialRelayUrl={runtime.cloudRelayUrl} disabled={busy} />
          </div>
        )}

        {hostSnap && (
          <>
            {hostAccountMismatch && (
              <SettingRow
                label={
                  <span className="flex flex-wrap items-center gap-2">
                    <span className="font-medium text-warning">
                      {zh ? '本机已绑定其他账号' : 'This device is bound to another account'}
                    </span>
                    <span className="text-xs text-[var(--text-muted)]">
                      {hostSnap.linkedEmail || hostSnap.cloudUserId}
                    </span>
                  </span>
                }
                description={
                  hostSwitchError ||
                  (zh
                    ? '本机远程访问当前关联在另一个 Kivio Link 账号下，切换到当前账号后其他设备才能自动发现本机。'
                    : 'Remote access on this computer is currently linked to another Kivio Link account. Switch it to your signed-in account so your other devices can discover it.')
                }
              >
                <Button
                  size="sm"
                  variant="primary"
                  disabled={busy || expired}
                  onClick={() => void runAction(switchLocalHostToCurrentAccount)}
                >
                  {zh ? '切换到当前账号' : 'Switch host to this account'}
                </Button>
              </SettingRow>
            )}

            <SettingRow
              className={runtime.cloudUser ? '' : 'border-t border-[var(--divider)]'}
              label={zh ? '允许远程访问本机' : 'Allow remote access to this device'}
              description={
                !runtime.cloudUser && !hostSnap.config.enabled
                  ? (zh
                      ? '登录 Kivio Link 账号后将自动开启，让同一账号下的其他电脑和手机自动发现并连接本机。'
                      : 'Turns on automatically after signing in to Kivio Link so other computers and phones on your account can discover and connect to this device.')
                  : !hostSnap.config.enabled
                    ? hostUnlinked
                      ? (zh
                          ? '本机在云端的绑定已失效，请重新关联账号以恢复远程访问。'
                          : 'This device was unlinked from Kivio Link. Link it again to restore remote access.')
                      : (zh ? '开启后，其他设备可通过 Kivio Link 连接本机。' : 'Let other devices connect through Kivio Link.')
                    : hostSnap.tunnelConnected
                      ? (zh
                          ? '本机已在线 · 其他电脑或手机登录同一账号即可自动发现并连接'
                          : 'Online · Other computers and phones signed into the same account can discover and connect automatically')
                      : !hostSnap.linked
                        ? (zh ? '本机尚未关联到当前 Kivio Link 账号。' : 'This device is not linked to your Kivio Link account yet.')
                        : (zh ? '本机暂未连接到 Kivio Link。' : 'This device is currently offline on Kivio Link.')
              }
            >
              <div className="flex flex-wrap items-center gap-2">
                {showRelinkButton && (
                  <Button
                    size="sm"
                    variant="primary"
                    disabled={busy}
                    onClick={() =>
                      void runAction(async () => {
                        setHostSwitchError(null)
                        try {
                          const updated = await registry.withCloudAccess((cloudToken) =>
                            hostKivioLinkApi.update({
                              enabled: true,
                              relayUrl: runtime.cloudRelayUrl,
                              cloudToken,
                              cloudEmail: runtime.cloudUser?.email ?? null,
                            }),
                          )
                          setHostSnap(updated)
                          await registry.refreshCloudEnvironments()
                        } catch (err) {
                          const formatted = formatHostSwitchError(err, hostSnap, zh)
                          setHostSwitchError(formatted)
                          throw new Error(formatted)
                        }
                      })
                    }
                  >
                    {hostUnlinked
                      ? (zh ? '重新关联本机' : 'Link again')
                      : (zh ? '立即关联本机' : 'Link this device')}
                  </Button>
                )}
                <Toggle
                  checked={hostSnap.config.enabled}
                  ariaLabel={
                    zh ? '允许远程访问本机' : 'Allow remote access to this device'
                  }
                  disabled={
                    busy ||
                    (!runtime.cloudUser && !hostSnap.config.enabled) ||
                    (expired && !hostSnap.config.enabled)
                  }
                  onChange={(enabled) =>
                    void runAction(async () => {
                      setHostSwitchError(null)
                      try {
                        const update = (cloudToken: string | null) =>
                          hostKivioLinkApi.update({
                            enabled,
                            relayUrl: runtime.cloudRelayUrl,
                            cloudToken,
                            cloudEmail: enabled ? (runtime.cloudUser?.email ?? null) : undefined,
                          })
                        const updated =
                          enabled && runtime.cloudUser
                            ? await registry.withCloudAccess(update)
                            : await update(null)
                        setHostSnap(updated)
                        if (enabled && runtime.cloudUser) await registry.refreshCloudEnvironments()
                      } catch (err) {
                        if (enabled) {
                          const formatted = formatHostSwitchError(err, hostSnap, zh)
                          setHostSwitchError(formatted)
                          throw new Error(formatted)
                        }
                        throw err
                      }
                    })
                  }
                />
              </div>
            </SettingRow>

            <SettingRow
              label={zh ? '本机名称' : 'Device name'}
              description={
                zh
                  ? '在其他设备的列表和通知中显示此名称；恢复默认将使用系统主机名。'
                  : 'Shown in device lists and notifications on your other devices. Reset uses the OS hostname.'
              }
            >
              <form
                onSubmit={(e) => {
                  e.preventDefault()
                  const next = (hostLabelDraft ?? '').trim()
                  if (!next || next === savedHostLabel.trim()) return
                  void runAction(async () => {
                    const updated = await hostKivioLinkApi.update({ label: next })
                    setHostSnap(updated)
                    registry.syncPrimaryLocalLabel?.(updated.label)
                    setHostLabelDraft(null)
                    if (runtime.cloudUser && !expired && !offline) {
                      await registry.refreshCloudEnvironments().catch(() => {})
                    }
                  })
                }}
                className="flex flex-wrap items-center gap-2"
              >
                <Input
                  className="w-44 max-w-full"
                  aria-label={zh ? '本机名称' : 'Device name'}
                  placeholder={hostSnap.label}
                  value={hostLabelValue}
                  onChange={(v) => setHostLabelDraft(v === savedHostLabel ? null : v)}
                  onKeyDown={(e) => {
                    if (e.key === 'Escape') {
                      e.preventDefault()
                      e.stopPropagation()
                      setHostLabelDraft(null)
                    }
                  }}
                  disabled={busy}
                />
                <Button
                  type="submit"
                  size="sm"
                  disabled={busy || !hostLabelDirty || !hostLabelValue.trim()}
                >
                  {zh ? '保存' : 'Save'}
                </Button>
                {hasCustomHostLabel && (
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    disabled={busy}
                    onClick={() =>
                      void runAction(async () => {
                        const updated = await hostKivioLinkApi.update({ label: '' })
                        setHostSnap(updated)
                        registry.syncPrimaryLocalLabel?.(updated.label)
                        setHostLabelDraft(null)
                        if (runtime.cloudUser && !expired && !offline) {
                          await registry.refreshCloudEnvironments().catch(() => {})
                        }
                      })
                    }
                  >
                    {zh ? '恢复默认' : 'Reset'}
                  </Button>
                )}
              </form>
            </SettingRow>

            {hostLastErrorSummary && !(hostUnlinked && !hostSnap.config.enabled && runtime.cloudUser) && (
              <p
                role="status"
                title={hostSnap.lastError ?? undefined}
                className="truncate pb-2 text-xs text-warning"
              >
                {zh ? `本机连接提示：${hostLastErrorSummary}` : `Host status: ${hostLastErrorSummary}`}
              </p>
            )}

            {hostSnap.config.requireConnectDeviceApproval && hostSnap.pendingDevices.length > 0 && (
              <SettingRow stack label={zh ? '待批准设备 · 请核对验证码' : 'Pending devices · Check the codes before approving'}>
                <div className="space-y-2">
                  {hostSnap.pendingDevices.map((dev) => (
                    <div
                      key={dev.proofKeyThumbprint}
                      className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--theme-surface-soft)] px-3 py-2 text-xs"
                    >
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-medium text-[var(--text)]">
                          {dev.label || (zh ? '待批准设备' : 'Pending device')}
                        </span>
                        <code className="rounded border border-[var(--border)] bg-[var(--bg)] px-2 py-0.5 font-mono font-semibold text-[var(--text)]">
                          {dev.verificationCode}
                        </code>
                      </div>
                      <Button
                        size="sm"
                        variant="primary"
                        disabled={busy}
                        onClick={() =>
                          void runAction(async () => {
                            setHostSnap(
                              await hostKivioLinkApi.approveDevice(dev.proofKeyThumbprint),
                            )
                          })
                        }
                      >
                        {zh ? '批准设备' : 'Approve'}
                      </Button>
                    </div>
                  ))}
                </div>
              </SettingRow>
            )}
          </>
        )}
      </SettingsGroup>

      <SettingsGroup
        title={zh ? '我的设备' : 'My devices'}
        actions={
          (canPairDirect || isDesktop) ? (
            <div className="flex flex-wrap items-center gap-2">
              {canPairDirect && (
                <Button
                  size="sm"
                  aria-expanded={addMode === 'direct'}
                  onClick={() => setAddMode(addMode === 'direct' ? 'none' : 'direct')}
                >
                  {addMode === 'direct' ? <X size={13} aria-hidden="true" /> : <Plus size={13} aria-hidden="true" />}
                  {zh ? '添加设备' : 'Add device'}
                </Button>
              )}
              {isDesktop && (
                <Button
                  size="sm"
                  aria-expanded={addMode === 'ssh'}
                  onClick={() => setAddMode(addMode === 'ssh' ? 'none' : 'ssh')}
                >
                  {addMode === 'ssh' ? <X size={13} aria-hidden="true" /> : <Terminal size={13} aria-hidden="true" />}
                  SSH
                </Button>
              )}
            </div>
          ) : undefined
        }
      >
        {canPairDirect && addMode === 'direct' && (
          <div className="my-3 space-y-3 rounded-lg bg-[var(--theme-surface-soft)] p-3">
            {isDesktop && (
              <div className="space-y-2 border-b border-[var(--theme-surface-border)] pb-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="inline-flex items-center gap-1.5 text-xs font-medium text-[var(--text)]">
                    <Wifi size={13} className="text-[var(--text-muted)]" aria-hidden="true" />
                    {zh ? '自动发现（局域网 / Tailscale）' : 'Discovered nearby (LAN / Tailscale)'}
                  </span>
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    disabled={nearbyScanning || busy}
                    onClick={() => void scanNearbyDevices()}
                  >
                    <RefreshCw size={12} className={nearbyScanning ? 'animate-spin' : ''} aria-hidden="true" />
                    {nearbyScanning ? (zh ? '扫描中…' : 'Scanning…') : (zh ? '重新扫描' : 'Rescan')}
                  </Button>
                </div>
                {nearbyDevices.length > 0 ? (
                  <ul className="space-y-1.5" aria-label={zh ? '发现的附近设备' : 'Discovered nearby devices'}>
                    {nearbyDevices.map((dev) => {
                      const alreadyAdded = runtime.entries.some(
                        (e) => e.target.environmentId === dev.environmentId,
                      )
                      const sourceLabel =
                        dev.source === 'lan+tailscale'
                          ? (zh ? '局域网 + Tailscale' : 'LAN + Tailscale')
                          : dev.source === 'tailscale'
                            ? 'Tailscale'
                            : (zh ? '局域网' : 'LAN')
                      const selected = directInput.trim() === dev.httpBaseUrl
                      return (
                        <li
                          key={dev.environmentId}
                          className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--bg)] px-2.5 py-2 text-xs"
                        >
                          <div className="flex min-w-0 flex-1 items-center gap-2">
                            <MachineGlyph machine={dev.machine ?? undefined} size={16} />
                            <div className="min-w-0">
                              <div className="flex min-w-0 items-center gap-1.5 whitespace-nowrap">
                                <span className="min-w-0 truncate font-medium text-[var(--text)]">{dev.label}</span>
                                <span className="shrink-0 rounded-full bg-[var(--bg-pill)] px-2 py-0.5 text-[11px] text-[var(--text-muted)]">
                                  {sourceLabel}
                                </span>
                                {(dev.tailscaleHttpsUrl || dev.httpBaseUrl.startsWith('https:')) && (
                                  <span className="shrink-0 rounded-full bg-[var(--success-soft)] px-2 py-0.5 text-[11px] font-medium text-[var(--success)]">
                                    HTTPS
                                  </span>
                                )}
                                {alreadyAdded && (
                                  <span className="shrink-0 text-[11px] text-[var(--text-faint)]">
                                    {zh ? '已添加' : 'Saved'}
                                  </span>
                                )}
                              </div>
                              <code className="block truncate font-mono text-[11px] text-[var(--text-muted)]">
                                {dev.httpBaseUrl}
                              </code>
                            </div>
                          </div>
                          <Button
                            type="button"
                            size="sm"
                            variant={selected ? 'primary' : 'default'}
                            disabled={busy}
                            onClick={() => {
                              setDirectInput(dev.httpBaseUrl)
                              setDirectTlsFingerprint(normalizeTlsFingerprint(dev.tlsFingerprint))
                            }}
                          >
                            {selected ? (zh ? '已填入' : 'Selected') : (zh ? '选用' : 'Use')}
                          </Button>
                        </li>
                      )
                    })}
                  </ul>
                ) : nearbyScannedOnce && !nearbyScanning ? (
                  <p className="text-xs text-[var(--text-muted)]">
                    {zh
                      ? '暂未发现局域网或 Tailscale 设备。请确认对方已开启「网页访问 → 局域网 / Tailscale」或 Tailscale HTTPS，或直接粘贴下方配对链接。'
                      : 'No LAN or Tailscale hosts found yet. Make sure the target enabled LAN / Tailscale access or Tailscale HTTPS, or paste a pairing URL below.'}
                  </p>
                ) : null}
              </div>
            )}

            <form
              onSubmit={(e) => void handleAddDirect(e)}
              className="grid grid-cols-[repeat(auto-fit,minmax(min(100%,146px),1fr))] items-end gap-3"
            >
              <label className="grid min-w-0 gap-1.5 text-xs text-[var(--text-muted)]">{zh ? '配对链接或主机地址' : 'Pairing URL or host address'}
                <Input
                  mono
                  aria-label={zh ? '配对链接或主机地址' : 'Pairing URL or host address'}
                  placeholder="https://host.tailxxxx.ts.net / http://192.168.1.50:3773/#pair=..."
                  value={directInput}
                  onChange={(value) => {
                    setDirectInput(value)
                    setDirectTlsFingerprint(undefined)
                  }}
                  disabled={busy}
                />
              </label>
              {!directInput.includes('pair=') && (
                <label className="grid min-w-0 gap-1.5 text-xs text-[var(--text-muted)]">{zh ? '一次性配对码' : 'One-time pairing code'}
                  <Input
                    type="password"
                    aria-label={zh ? '一次性配对码' : 'One-time pairing code'}
                    placeholder={zh ? '配对码' : 'Pairing code'}
                    value={directCode}
                    onChange={setDirectCode}
                    disabled={busy}
                  />
                </label>
              )}
              <Button
                type="submit"
                variant="primary"
                size="sm"
                disabled={
                  busy ||
                  !directInput.trim() ||
                  (!directInput.includes('pair=') && !directCode.trim())
                }
              >
                {zh ? '验证并连接' : 'Verify & Connect'}
              </Button>
            </form>
          </div>
        )}

        {addMode === 'ssh' && (
          <form
            onSubmit={(e) => void handleAddSsh(e)}
            className="my-3 grid grid-cols-[repeat(auto-fit,minmax(min(100%,146px),1fr))] items-end gap-3 rounded-lg bg-[var(--theme-surface-soft)] p-3"
          >
            <label className="grid min-w-0 gap-1.5 text-xs text-[var(--text-muted)]">{zh ? 'SSH 别名' : 'SSH alias'}
              <Input
                aria-label={zh ? 'SSH 别名' : 'SSH alias'}
                placeholder={zh ? '显示名称' : 'Alias'}
                value={sshAlias}
                onChange={setSshAlias}
                disabled={busy}
              />
            </label>
            <label className="grid min-w-0 gap-1.5 text-xs text-[var(--text-muted)]">{zh ? 'SSH 主机名或 IP' : 'SSH hostname'}
              <Input
                mono
                aria-label={zh ? 'SSH 主机名或 IP' : 'SSH hostname'}
                placeholder="dev-box.example.com"
                value={sshHostname}
                onChange={setSshHostname}
                disabled={busy}
              />
            </label>
            <label className="grid min-w-0 gap-1.5 text-xs text-[var(--text-muted)]">{zh ? 'SSH 用户名' : 'SSH username'}
              <Input
                mono
                aria-label={zh ? 'SSH 用户名' : 'SSH username'}
                placeholder={zh ? '用户名' : 'Username'}
                value={sshUsername}
                onChange={setSshUsername}
                disabled={busy}
              />
            </label>
            <label className="grid min-w-0 gap-1.5 text-xs text-[var(--text-muted)]">{zh ? 'SSH 端口' : 'SSH port'}
              <Input
                type="number"
                min={1}
                max={65535}
                aria-label={zh ? 'SSH 端口' : 'SSH port'}
                value={sshPort}
                onChange={setSshPort}
                disabled={busy}
              />
            </label>
            <Button
              type="submit"
              variant="primary"
              size="sm"
              disabled={busy || !sshHostname.trim()}
            >
              {zh ? '连接 SSH 主机' : 'Connect SSH'}
            </Button>
          </form>
        )}

        {runtime.entries.length === 0 && addMode === 'none' && (
          <p className="py-4 text-xs text-[var(--text-muted)]">
            {zh ? '暂无设备，可使用配对链接添加。' : 'No devices yet. Add one with a pairing link.'}
          </p>
        )}
        {runtime.entries.map((entry) => {
          const envId = entry.target.environmentId
          const envState = runtime.states[envId]
          const isPrimary = entry.target.kind === 'PrimaryLocal'
          const savedRoutes = connectionRoutes(entry)
          const savedIds = savedRoutes.map((r) => connectionRouteId(r.target))
          const pendingOrder = pendingRouteOrder(pendingOrders[envId] ?? null, savedIds)
          const orderedRoutes = pendingOrder
            ? pendingOrder
                .map((id) => savedRoutes.find((r) => connectionRouteId(r.target) === id))
                .filter((r): r is NonNullable<typeof r> => r !== undefined)
            : savedRoutes

          const showDetails = deviceDetails[envId] ?? orderedRoutes.some(
            route => envState?.refusedRouteIds.includes(connectionRouteId(route.target)),
          )
          const entryLabel = displayName(entry)
          const cloudMeta = runtime.cloudEnvironments.find((c) => c.environmentId === envId)
          const approvalPendingFailure =
            envState?.phase !== 'connected' &&
            envState?.lastFailure?._tag === 'ConnectionTransientError' &&
            envState.lastFailure.reason === 'approval-pending'
              ? envState.lastFailure
              : null
          const peerSync =
            !isPrimary && envState?.phase === 'connected' ? peerAutoSyncStatuses[envId] : undefined
          const diagnosis = envState
            ? presentConnectionDiagnosis({
                hostLabel: entryLabel,
                state: envState,
                via: entry.target.kind === 'KivioLink' ? 'relay' : 'direct',
                relayStatus: cloudMeta,
                zh,
              })
            : null

          const resInfo = runtime.resources[envId]?.snapshot

          return (
            <div
              key={envId}
              className="space-y-2 border-t border-[var(--theme-surface-border)] py-3 first:border-t-0"
            >
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div className="flex min-w-0 flex-1 basis-52 items-center gap-3">
                  <span className={`grid size-10 shrink-0 place-items-center rounded-xl ${isPrimary
                    ? 'bg-[var(--accent-soft)] text-[var(--accent)]'
                    : 'bg-[var(--theme-surface-muted)] text-[var(--text-muted)]'}`}>
                    <MachineGlyph machine={entry.machine} size={23} />
                  </span>
                  <div className="min-w-0 space-y-1">
                    <div className="flex items-center gap-2">
                      <span className="truncate text-sm font-semibold" title={entryLabel}>{entryLabel}</span>
                      <span className="shrink-0">
                        <PillBadge active={envState?.phase === 'connected' || (isPrimary && !envState)}>
                          {envState?.phase === 'connected' || (isPrimary && !envState) ? (zh ? '已连接' : 'Connected')
                            : approvalPendingFailure ? (zh ? '等待对端批准' : 'Awaiting approval')
                              : envState?.phase === 'connecting' ? (zh ? '连接中' : 'Connecting')
                                : envState?.network === 'offline' ? (zh ? '本机离线' : 'Offline')
                                  : cloudMeta?.status === 'offline' && !unavailable ? (zh ? '设备离线' : 'Device offline')
                                    : envState?.quietOffline ? (zh ? '休眠中' : 'Sleeping') : (zh ? '未连接' : 'Disconnected')}
                        </PillBadge>
                      </span>
                    </div>
                    <div className="flex flex-wrap gap-x-3 text-xs text-[var(--text-muted)]">
                      <span>{isPrimary ? (zh ? '本机' : 'This device') : entry.target.kind === 'KivioLink'
                        ? 'Kivio Link' : entry.target.kind === 'Ssh' ? 'SSH' : (zh ? '直连' : 'Direct')}</span>
                      {entry.alwaysOn === false && <span>{zh ? '随身设备' : 'Portable'}</span>}
                      {approvalPendingFailure?.verificationCode && (
                        <span className="font-mono font-medium text-warning">
                          {zh
                            ? `验证码 ${approvalPendingFailure.verificationCode}`
                            : `Code ${approvalPendingFailure.verificationCode}`}
                        </span>
                      )}
                      {peerSync?.phase === 'synced' && (
                        <span className="text-[var(--success)]">
                          {zh ? 'Bot 协作已就绪' : 'Bot sync ready'}
                        </span>
                      )}
                      {peerSync?.phase === 'syncing' && (
                        <span>{zh ? 'Bot 协作同步中' : 'Syncing Bot link'}</span>
                      )}
                      {peerSync?.phase === 'error' && (
                        <span className="truncate text-warning" title={peerSync.lastError}>
                          {zh
                            ? `Bot 协作未就绪：${summarizeHostError(peerSync.lastError, zh)}`
                            : `Bot sync error: ${summarizeHostError(peerSync.lastError, zh)}`}
                        </span>
                      )}
                      {resInfo && resInfo.cpuUtilization !== null && (
                        <span className="tabular-nums">
                          CPU {Math.round(resInfo.cpuUtilization * 100)}% · RAM{' '}
                          {Math.round((resInfo.availableMemoryBytes / Math.max(1, resInfo.totalMemoryBytes)) * 100)}% {zh ? '可用' : 'free'}
                        </span>
                      )}
                    </div>
                  </div>
                </div>
                <div className="flex flex-wrap items-center gap-2">
                  {!isPrimary && (
                    <>
                      {cloudMeta && !hasKivioLinkRoute(entry) && (
                        <Button
                          size="sm"
                          disabled={busy}
                          onClick={() => void runAction(() => registry.addCloudRoute(envId))}
                        >
                          <Cloud size={13} aria-hidden="true" />
                          {zh ? '添加 Kivio Link 备用线路' : 'Add Kivio Link fallback'}
                        </Button>
                      )}
                      <Toggle
                        checked={entry.enabled}
                        ariaLabel={
                          zh ? `启用 ${entryLabel}` : `Enable ${entryLabel}`
                        }
                        disabled={busy}
                        onChange={(enabled) =>
                          void runAction(() => registry.setEnvironmentEnabled(envId, enabled))
                        }
                      />
                    </>
                  )}
                  <IconButton
                    size="sm"
                    label={zh ? `${entryLabel} 设备详情` : `Device details for ${entryLabel}`}
                    aria-expanded={showDetails}
                    onClick={() => setDeviceDetails(prev => ({ ...prev, [envId]: !showDetails }))}
                  >
                    <ChevronRight size={15} className={showDetails ? 'rotate-90' : ''} aria-hidden="true" />
                  </IconButton>
                </div>
              </div>
              {showDetails && (
                <div className="space-y-3 rounded-lg bg-[var(--theme-surface-soft)] p-3 text-xs">
                  {/* Routes list with drag-reorder, keyboard/button reorder, and 1-click "Pair directly" */}
                  <div className="space-y-1.5">
                    {orderedRoutes.length > 1 && <span className="text-[11px] font-medium text-[var(--text-muted)]">
                      {zh
                        ? '线路优先级 · 拖动调整顺序，使用备用线路时每 60 秒检查一次首选直连。'
                        : 'Drag to reorder routes. Preferred direct routes are checked every 60 seconds on fallback.'}
                    </span>}
                    <ul className="space-y-1.5" aria-label={`${entryLabel} routes`}>
                      {orderedRoutes.map((route, idx) => {
                        const rId = connectionRouteId(route.target)
                        const isCurrentRoute =
                          envState?.phase === 'connected' && envState.activeRouteId === rId
                        const isRefused = envState?.refusedRouteIds.includes(rId) ?? false
                        const addr = connectionRouteAddress(route)
                        const canPairDirect =
                          isRelayLearnedRoute(route) && envState?.phase === 'connected'
                        const removable = !isPrimary && canRemoveRoute(orderedRoutes, route)

                        return (
                          <li
                            key={rId}
                            draggable={!isPrimary && orderedRoutes.length > 1}
                            onDragStart={() => setDraggingRoute({ envId, routeId: rId })}
                            onDragEnd={() => setDraggingRoute(null)}
                            onDragOver={(e) => {
                              if (draggingRoute?.envId === envId) e.preventDefault()
                            }}
                            onDrop={() => {
                              if (!draggingRoute || draggingRoute.envId !== envId) return
                              const fromIdx = orderedRoutes.findIndex(
                                (r) => connectionRouteId(r.target) === draggingRoute.routeId,
                              )
                              setDraggingRoute(null)
                              if (fromIdx !== -1 && fromIdx !== idx) {
                                void handleMoveRoute(entry, fromIdx, idx)
                              }
                            }}
                            className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--bg)] px-2.5 py-1.5 text-xs"
                          >
                            <div className="flex min-w-0 flex-wrap items-center gap-2">
                              {!isPrimary && orderedRoutes.length > 1 && (
                                <GripVertical
                                  size={13}
                                  className="shrink-0 cursor-grab text-[var(--text-faint)]"
                                  aria-hidden="true"
                                />
                              )}
                              <span className="font-medium text-[var(--text)]">
                                {connectionRouteLabelText(route, zh)}
                              </span>
                              {addr && (
                                <code className="min-w-0 max-w-full truncate font-mono text-[11px] text-[var(--text-muted)]">
                                  {addr}
                                </code>
                              )}
                              {isCurrentRoute && (
                                <PillBadge active>{zh ? '当前生效' : 'In use'}</PillBadge>
                              )}
                              {isRefused && (
                                <span className="rounded bg-danger-soft px-1.5 py-0.5 text-[11px] text-danger">
                                  {zh ? '凭据被拒' : 'Credential refused'}
                                </span>
                              )}
                            </div>

                            <div className="flex items-center gap-1.5">
                              {canPairDirect && (
                                <Button
                                  size="sm"
                                  disabled={busy}
                                  onClick={() =>
                                    void runAction(async () => {
                                      await registry.pairLearnedRouteDirectly(envId, rId)
                                    })
                                  }
                                >
                                  <Link2 size={12} aria-hidden="true" />
                                  {zh ? '直接配对' : 'Pair directly'}
                                </Button>
                              )}
                              {!isPrimary && orderedRoutes.length > 1 && (
                                <>
                                  <IconButton
                                    size="xs"
                                    variant="ghost"
                                    label={zh ? '上移路由' : 'Move route up'}
                                    disabled={busy || idx === 0}
                                    onClick={() => void handleMoveRoute(entry, idx, idx - 1)}
                                  >
                                    <ArrowUp size={12} aria-hidden="true" />
                                  </IconButton>
                                  <IconButton
                                    size="xs"
                                    variant="ghost"
                                    label={zh ? '下移路由' : 'Move route down'}
                                    disabled={busy || idx === orderedRoutes.length - 1}
                                    onClick={() => void handleMoveRoute(entry, idx, idx + 1)}
                                  >
                                    <ArrowDown size={12} aria-hidden="true" />
                                  </IconButton>
                                </>
                              )}
                              {removable && (
                                <IconButton
                                  size="xs"
                                  variant="danger"
                                  label={zh ? '移除此路由' : 'Remove route'}
                                  disabled={busy}
                                  onClick={() =>
                                    void runAction(() => registry.removeRoute(envId, rId))
                                  }
                                >
                                  <Trash2 size={12} aria-hidden="true" />
                                </IconButton>
                              )}
                            </div>
                          </li>
                        )
                      })}
                    </ul>
                  </div>
                  {!isPrimary && (
                    <div className="flex justify-end">
                      <Button
                        size="sm"
                        variant="danger"
                        aria-label={zh ? `移除 ${entryLabel}` : `Remove ${entryLabel}`}
                        disabled={busy}
                        onClick={() => void runAction(() => registry.removeEnvironment(envId))}
                      >
                        <Trash2 size={13} aria-hidden="true" />
                        {zh ? '移除设备' : 'Remove device'}
                      </Button>
                    </div>
                  )}
                </div>
              )}

              {/* 4-Hop Connection Diagnostics Panel */}
              {diagnosis && !envState?.quietOffline && (
                <ConnectionDiagnosisPanel
                  hostLabel={entryLabel}
                  diagnosis={diagnosis}
                  zh={zh}
                  onRetry={() => registry.retryEnvironment(envId)}
                />
              )}
            </div>
          )
        })}

        {hiddenCloudEnvironments.length > 0 && (
          <div className="space-y-2 border-t border-[var(--theme-surface-border)] py-3">
            <div className="text-xs font-medium text-[var(--text-muted)]">
              {zh ? '已隐藏的同账号设备' : 'Hidden devices on this account'}
            </div>
            <ul
              className="space-y-1.5"
              aria-label={zh ? '已隐藏的同账号设备' : 'Hidden devices on this account'}
            >
              {hiddenCloudEnvironments.map((env) => {
                const platform = env.descriptor?.platform
                const metaParts = [
                  platform?.machine || platform?.os,
                  env.status === 'online' ? (zh ? '在线' : 'Online') : (zh ? '离线' : 'Offline'),
                ].filter(Boolean)
                return (
                  <li
                    key={env.environmentId}
                    className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--theme-surface-soft)] px-3 py-2 text-xs"
                  >
                    <div className="flex min-w-0 flex-1 items-center gap-2.5">
                      <MachineGlyph machine={platform?.machine ?? undefined} size={18} />
                      <div className="min-w-0">
                        <div className="truncate font-medium text-[var(--text)]">
                          {env.label || env.environmentId}
                        </div>
                        {metaParts.length > 0 && (
                          <div className="truncate text-[11px] text-[var(--text-muted)]">
                            {metaParts.join(' · ')}
                          </div>
                        )}
                      </div>
                    </div>
                    <div className="flex flex-wrap items-center gap-2">
                      <Button
                        size="sm"
                        variant="primary"
                        disabled={busy}
                        onClick={() =>
                          void runAction(() => registry.adoptRemovedCloudEnvironment(env.environmentId))
                        }
                      >
                        {zh ? '恢复显示' : 'Restore'}
                      </Button>
                      <Button
                        size="sm"
                        variant="danger"
                        disabled={busy || expired}
                        onClick={() =>
                          void runAction(async () => {
                            await registry.withCloudAccess((accessToken) =>
                              kivioLinkCloudApi.unlinkEnvironment({
                                relayUrl: runtime.cloudRelayUrl,
                                accessToken,
                                environmentId: env.environmentId,
                              }),
                            )
                            await registry.refreshCloudEnvironments()
                          })
                        }
                      >
                        {zh ? '从账号解绑' : 'Unlink from account'}
                      </Button>
                    </div>
                  </li>
                )
              })}
            </ul>
          </div>
        )}
      </SettingsGroup>

      {(hostSnap || (isDesktop && remoteEntries.length > 0)) && (
      <details className="group">
        <summary className="flex cursor-pointer list-none items-center gap-1.5 py-1 group-open:mb-3 text-[13px] font-medium text-[var(--text-muted)] hover:text-[var(--text)]">
          <ChevronRight size={15} className="group-open:rotate-90" aria-hidden="true" />
          {zh ? '高级设置' : 'Advanced settings'}
        </summary>
        {hostSnap && (
          <SettingsGroup title={zh ? '设备授权与通知' : 'Device access and notifications'}>
            <SettingRow
              label={
                zh
                  ? '新设备首次连接需批准'
                  : 'Require approval for new Kivio Link devices'
              }
              description={
                zh
                  ? '同一账号的新设备也需要核对验证码。'
                  : 'New devices on your account must display a matching XXXX-XXXX code and be approved before connecting.'
              }
            >
              <Toggle
                checked={hostSnap.config.requireConnectDeviceApproval}
                ariaLabel={
                  zh
                    ? '新设备首次连接需批准'
                    : 'Require approval for new Kivio Link devices'
                }
                disabled={busy}
                onChange={(requireConnectDeviceApproval) =>
                  void runAction(async () => {
                    setHostSnap(
                      await hostKivioLinkApi.update({ requireConnectDeviceApproval }),
                    )
                  })
                }
              />
            </SettingRow>

            <SettingRow
              label={
                zh
                  ? '跨设备活动提醒'
                  : 'Agent awareness notifications (redacted)'
              }
              description={
                zh
                  ? '只同步运行状态，不发送提示词、代码或文件内容。'
                  : 'Publishes redacted run status (running, waiting, completed, failed); never sends prompts, code, or files.'
              }
            >
              <Toggle
                checked={hostSnap.config.notificationsEnabled ?? true}
                ariaLabel={
                  zh
                    ? '跨设备活动提醒'
                    : 'Agent awareness notifications (redacted)'
                }
                disabled={busy}
                onChange={(notificationsEnabled) =>
                  void runAction(async () => {
                    setHostSnap(
                      await hostKivioLinkApi.update({ notificationsEnabled }),
                    )
                  })
                }
              />
            </SettingRow>

            <SettingRow
              label={
                zh
                  ? '本机离线时暂存外部 Webhook'
                  : 'Hold inbound webhooks while offline'
              }
              description={
                zh
                  ? '当本机休眠或断网时由 Kivio Link 暂存 Webhook 请求（上限 64 条 / 24 小时），重连后自动唤醒投递。'
                  : 'Queues up to 64 inbound webhooks for 24h while this host is offline and drains automatically upon reconnect.'
              }
            >
              <Toggle
                checked={hostSnap.config.holdWebhooksWhileOffline ?? false}
                ariaLabel={
                  zh
                    ? '本机离线时暂存外部 Webhook'
                    : 'Hold inbound webhooks while offline'
                }
                disabled={busy}
                onChange={(holdWebhooksWhileOffline) =>
                  void runAction(async () => {
                    setHostSnap(
                      await hostKivioLinkApi.update({ holdWebhooksWhileOffline }),
                    )
                  })
                }
              />
            </SettingRow>

            {hostSnap.config.requireConnectDeviceApproval && (
              <SettingRow
                stack
                label={
                  <span className="inline-flex items-center gap-1.5">
                    <ShieldCheck size={14} className="text-[var(--text-muted)]" aria-hidden="true" />
                    {zh ? '设备短码审批与白名单' : 'Device approval & trusted keys'}
                  </span>
                }
              >
                <div className="space-y-2">
                  <form
                    onSubmit={(e) => {
                      e.preventDefault()
                      if (!manualDeviceCode.trim()) return
                      void runAction(async () => {
                        setHostSnap(
                          await hostKivioLinkApi.approveDevice(manualDeviceCode.trim()),
                        )
                        setManualDeviceCode('')
                      })
                    }}
                    className="flex flex-wrap items-center gap-2"
                  >
                    <Input
                      className="w-44"
                      mono
                      aria-label={zh ? '输入设备短核验码' : 'Device verification code'}
                      placeholder="XXXX-XXXX"
                      value={manualDeviceCode}
                      onChange={setManualDeviceCode}
                      disabled={busy}
                    />
                    <Button
                      type="submit"
                      size="sm"
                      disabled={busy || !manualDeviceCode.trim()}
                    >
                      {zh ? '按短码批准' : 'Approve code'}
                    </Button>
                  </form>

                  {hostSnap.approvedDevices.map((dev) => (
                    <div
                      key={dev.proofKeyThumbprint}
                      className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--bg-input-subtle)] px-3 py-2 text-xs"
                    >
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-medium text-[var(--text)]">
                          {dev.label || (zh ? '已信任设备' : 'Trusted device')}
                        </span>
                        <code className="font-mono text-[var(--text-muted)]">
                          {dev.verificationCode}
                        </code>
                      </div>
                      <Button
                        size="sm"
                        variant="danger"
                        disabled={busy}
                        onClick={() =>
                          void runAction(async () => {
                            setHostSnap(
                              await hostKivioLinkApi.revokeDevice(dev.proofKeyThumbprint),
                            )
                          })
                        }
                      >
                        {zh ? '吊销信任' : 'Revoke'}
                      </Button>
                    </div>
                  ))}
                </div>
              </SettingRow>
            )}
          </SettingsGroup>
        )}
        {isDesktop && remoteEntries.length > 0 && (
          <SettingsGroup title={zh ? '端口转发' : 'Port forwarding'}>
            <SettingRow
              stack
              label={
                <span className="inline-flex items-center gap-1.5">
                  <Network size={14} className="text-[var(--text-muted)]" aria-hidden="true" />
                  {zh ? '新建远程端口转发' : 'Forward remote localhost preview port'}
                </span>
              }
              description={
                zh
                  ? '仅限当前操作系统登录用户 UID 访问，失败时直接报错，绝不静默回退到本机 localhost。'
                  : 'Restricted to your local OS user UID; fails closed and never silently falls back to local localhost.'
              }
            >
              <form
                onSubmit={(e) => {
                  e.preventDefault()
                  const targetEnv = tunnelEnvId || remoteEntries[0]?.target.environmentId
                  const port = Number(tunnelRemotePort)
                  if (!targetEnv || !Number.isInteger(port) || port < 1 || port > 65535) return
                  void runAction(async () => {
                    const targetEntry = remoteEntries.find((en) => en.target.environmentId === targetEnv)
                    const prepared = registry.getSupervisor(targetEnv)?.getPrepared() ?? null
                    let previewWsUrl: string | undefined
                    let bearerToken: string | undefined
                    let dpopToken: string | undefined
                    if (targetEntry?.target.kind !== 'Ssh') {
                      const wsBase = prepared
                        ? toWebSocketBaseUrl(prepared.httpBaseUrl)
                        : targetEntry
                          ? (connectionRoutes(targetEntry)
                              .map((r) => routeWsBaseUrl(r))
                              .find((u): u is string => Boolean(u)) ?? undefined)
                          : undefined
                      if (wsBase) {
                        previewWsUrl = joinBaseUrlPath(wsBase, '/api/v1/preview/tunnel')
                      }
                      if (prepared?.httpAuthorization.kind === 'Bearer') {
                        bearerToken = prepared.httpAuthorization.token
                      } else if (prepared?.httpAuthorization.kind === 'Dpop') {
                        dpopToken = prepared.httpAuthorization.accessToken
                      }
                    }
                    const created = await desktopPreviewTunnelApi.open({
                      environmentId: targetEnv,
                      remotePort: port,
                      ...(previewWsUrl ? { previewWsUrl } : {}),
                      ...(bearerToken ? { bearerToken } : {}),
                      ...(dpopToken ? { dpopToken } : {}),
                    })
                    setTunnels((prev) => [...prev.filter((t) => t.tunnelId !== created.tunnelId), created])
                  })
                }}
                className="flex flex-wrap items-center gap-2"
              >
                <Select
                  className="w-52 max-w-full"
                  ariaLabel={zh ? '选择远程主机' : 'Select remote environment'}
                  value={tunnelEnvId || remoteEntries[0]?.target.environmentId || ''}
                  onChange={setTunnelEnvId}
                  options={remoteEntries.map((e) => ({
                    value: e.target.environmentId,
                    label: displayName(e),
                  }))}
                  disabled={busy}
                />
                <Input
                  className="w-28"
                  type="number"
                  min={1}
                  max={65535}
                  aria-label={zh ? '远程 localhost 端口' : 'Remote localhost port'}
                  value={tunnelRemotePort}
                  onChange={setTunnelRemotePort}
                  disabled={busy}
                />
                <Button type="submit" size="sm" variant="primary" disabled={busy}>
                  {zh ? '开启回环隧道' : 'Open preview tunnel'}
                </Button>
              </form>

              {tunnels.length > 0 && (
                <div className="mt-2.5 space-y-2">
                  {tunnels.map((tunnel) => (
                    <div
                      key={tunnel.tunnelId}
                      className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--theme-surface-soft)] px-3 py-2 text-xs"
                    >
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-medium text-[var(--text)]">
                          {tunnel.environmentLabel || tunnel.environmentId} : {tunnel.remotePort}
                        </span>
                        <code className="rounded bg-[var(--bg)] px-2 py-0.5 font-mono text-[11px] text-[var(--text)]">
                          SOCKS5 {tunnel.localSocksAddr}
                        </code>
                      </div>
                      <div className="flex items-center gap-2">
                        <Button
                          size="sm"
                          disabled={busy}
                          onClick={() =>
                            void runAction(async () => {
                              await api.chatWriteClipboardText(tunnel.localSocksAddr)
                              setCopiedTunnelId(tunnel.tunnelId)
                              window.setTimeout(() => setCopiedTunnelId(null), 1500)
                            })
                          }
                        >
                          {copiedTunnelId === tunnel.tunnelId ? (
                            <Check size={12} aria-hidden="true" />
                          ) : (
                            <Copy size={12} aria-hidden="true" />
                          )}
                          {zh ? '复制代理' : 'Copy SOCKS5'}
                        </Button>
                        <Button
                          size="sm"
                          variant="danger"
                          disabled={busy}
                          onClick={() =>
                            void runAction(async () => {
                              await desktopPreviewTunnelApi.close(tunnel.tunnelId)
                              setTunnels((prev) =>
                                prev.filter((t) => t.tunnelId !== tunnel.tunnelId),
                              )
                            })
                          }
                        >
                          {zh ? '关闭' : 'Close'}
                        </Button>
                      </div>
                    </div>
                  ))}
                </div>
              )}
            </SettingRow>
          </SettingsGroup>
        )}
      </details>
      )}
    </div>
  )
}
