import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { extractRemotePolicyError } from '../api/environmentContracts'
import {
  environmentCapabilities,
  environmentView,
  subscribeEnvironmentCapabilities,
  subscribeEnvironmentView,
} from '../api/environmentView'
import { peerLinksApi, type PeerInvitationInfo, type PeerSettingsSnapshot } from '../api/peerHandoffContracts'
import { Button } from '../components/Button'
import { notifyError } from '../components/appNoticeStore'
import { deviceLabels } from '../components/deviceLabels'
import {
  getSharedEnvironmentRegistry,
  hasHealthyFullAccessLink,
  markPeerEnvironmentUnlinked,
  syncPeerLinkForEnvironment,
  useEnvironmentRuntimeSnapshot,
  usePeerLinkAutoSyncStatuses,
} from '../environment-runtime/public/index'
import { SettingRow, SettingsGroup } from './components'
import { Input, Select, TextArea } from './public/controls'

type Snapshot = PeerSettingsSnapshot
type Invitation = PeerInvitationInfo

export function LinkedEnvironments({ zh }: { zh: boolean }) {
  const [open, setOpen] = useState(false)
  const [snapshot, setSnapshot] = useState<Snapshot>({ incoming: [], requests: [] })
  const [targets, setTargets] = useState<{ id: string; name: string }[]>([])
  const [thread, setThread] = useState('')
  const [repeatableTask, setRepeatableTask] = useState('')
  const [issued, setIssued] = useState<Invitation | null>(null)
  const [invitation, setInvitation] = useState('')
  const [port, setPort] = useState('')
  const [busy, setBusy] = useState(false)
  const [requestId, setRequestId] = useState('')
  const [status, setStatus] = useState('')
  const [pollFailed, setPollFailed] = useState(false)
  const [requiresFullDevice, setRequiresFullDevice] = useState(false)
  const [peerUrl, setPeerUrl] = useState('')
  const [peerCode, setPeerCode] = useState('')
  const [peerAccess, setPeerAccess] = useState('full_access')
  const [peerInviteAccess, setPeerInviteAccess] = useState('full_access')
  const [peerInviteIssued, setPeerInviteIssued] = useState<PeerInvitationInfo | null>(null)
  const managementSession = useRef(0)
  const runtimeSnapshot = useEnvironmentRuntimeSnapshot()
  const autoSyncStatuses = usePeerLinkAutoSyncStatuses()
  const envCapabilities = useSyncExternalStore(
    subscribeEnvironmentCapabilities,
    environmentCapabilities,
    environmentCapabilities,
  )
  const currentEnvView = useSyncExternalStore(
    subscribeEnvironmentView,
    environmentView,
    environmentView,
  )
  const canManagePeerLinks =
    envCapabilities.sessionTier === 'local_admin' ||
    envCapabilities.sessionTier === 'owner_full_device'

  useEffect(() => {
    if (canManagePeerLinks) setRequiresFullDevice(false)
  }, [canManagePeerLinks])

  const connectedOwnerHosts = useMemo(() => {
    if (!currentEnvView.primaryLocal) return []
    const registry = getSharedEnvironmentRegistry()
    const primaryId = runtimeSnapshot.primaryLocalEnvironmentId
    const labelOf = deviceLabels(runtimeSnapshot.entries)
    return runtimeSnapshot.entries
      .filter(entry => {
        const envId = entry.target.environmentId
        if (!entry.enabled || envId === primaryId) return false
        if (runtimeSnapshot.states[envId]?.phase !== 'connected') return false
        const session = registry.getSupervisor(envId)?.getSession()
        return session?.getSessionTier?.() === 'owner_full_device'
      })
      .map(entry => ({
        environmentId: entry.target.environmentId,
        label: labelOf(entry),
      }))
  }, [runtimeSnapshot, currentEnvView.primaryLocal])

  useEffect(() => {
    if (!open || !canManagePeerLinks || requiresFullDevice) return
    const session = managementSession.current
    void peerLinksApi.targets().then(result => {
      if (session === managementSession.current) setTargets(result.targets)
    }).catch(error => {
      if (session !== managementSession.current) return
      if (extractRemotePolicyError(error)?.code === 'requires_full_device') {
        setRequiresFullDevice(true)
        return
      }
      notifyError(String(error))
    })
    return () => { managementSession.current += 1 }
  }, [open, canManagePeerLinks, requiresFullDevice])

  useEffect(() => {
    if (!open || busy || !canManagePeerLinks || requiresFullDevice) return
    let active = true
    let stopPolling = false
    let timer: ReturnType<typeof setTimeout>
    async function refresh() {
      try {
        const next = await peerLinksApi.list()
        if (active) {
          setSnapshot(next)
          setPollFailed(false)
          setIssued(current => current && next.incoming.some(link => link.id === current.id && !link.paired) ? current : null)
        }
      } catch (err) {
        if (extractRemotePolicyError(err)?.code === 'requires_full_device') {
          stopPolling = true
          if (active) {
            setRequiresFullDevice(true)
            setPollFailed(false)
          }
        } else if (active) {
          setPollFailed(true)
        }
      } finally {
        if (active && !stopPolling) timer = setTimeout(refresh, 3000)
      }
    }
    void refresh()
    return () => { active = false; clearTimeout(timer) }
  }, [open, busy, canManagePeerLinks, requiresFullDevice])

  async function run<T>(operation: () => Promise<T>, onSuccess?: (result: T) => void) {
    const session = managementSession.current
    setBusy(true)
    setStatus('')
    try {
      const result = await operation()
      if (session === managementSession.current) onSuccess?.(result)
    } catch (error) {
      if (session === managementSession.current) notifyError(String(error))
    } finally {
      setBusy(false)
    }
  }

  const requested = snapshot.requests.find(item => item.id === requestId)
  const connectedHostIds = new Set(connectedOwnerHosts.map(host => host.environmentId))
  const manualOutgoingLinks = (snapshot.outgoing ?? []).filter(
    link => !connectedHostIds.has(link.environmentId),
  )
  const targetLabels: Record<string, string> = {
    agent: zh ? '代理' : 'Agent', model: zh ? '模型' : 'Model',
    provider_id: zh ? '提供商' : 'Provider', project_id: zh ? '项目 ID' : 'Project ID',
    project: zh ? '项目' : 'Project', cwd: zh ? '工作目录' : 'Working directory',
    sandbox: zh ? '权限模式' : 'Permission mode',
  }
  return <SettingsGroup title={zh ? '已连接的环境' : 'Linked environments'}>
    <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--theme-surface-border)] py-2.5 text-xs text-[var(--text-muted)]">
      <span>
        {zh
          ? '在「设置 → 远程访问」登录同一 Kivio Link 账号即可自动发现设备并同步 Bot 协作链接，无需手动配对码。'
          : 'Sign into the same Kivio Link account in Settings → Remote Access to automatically discover devices and sync Bot collaboration links without manual pairing codes.'}
      </span>
      <Button
        size="sm"
        variant="ghost"
        onClick={() => {
          window.location.hash = '#chat/settings?tab=remote'
        }}
      >
        {zh ? '前往远程访问' : 'Open Remote Access'}
      </Button>
    </div>
    <SettingRow label={zh ? '跨设备协作与任务' : 'Tasks between devices'} description={zh
      ? '已登录全权访问的在线设备会自动同步双向持久连接，使本机与对端 Bot 可直接协作；也支持手动配对与任务审阅。'
      : 'Connected full-access devices automatically sync bidirectional persistent links for cross-device Bot collaboration. Manual pairing and task review remain available.'}>
      <Button onClick={() => {
        setOpen(!open); setInvitation(''); setIssued(null); setRequestId(''); setStatus(''); setPollFailed(false)
        if (!open && canManagePeerLinks) setRequiresFullDevice(false)
      }}>
        {open ? (zh ? '收起' : 'Close') : (zh ? '管理连接' : 'Manage links')}
      </Button>
    </SettingRow>
    {open && (!canManagePeerLinks || requiresFullDevice) && (
      <p role="status" className="kv-row-desc">
        {zh
          ? '跨设备 Bot 链接需要全权设备 HTTPS/DPoP 或 Kivio Link 会话。'
          : 'Cross-device Bot links require a full-device HTTPS/DPoP or Kivio Link session.'}
      </p>
    )}
    {open && canManagePeerLinks && !requiresFullDevice && <>
      {pollFailed && <p role="status" className="kv-row-desc">{zh ? '暂时无法刷新连接，正在重试。' : 'Could not refresh links. Retrying…'}</p>}
      {connectedOwnerHosts.map(host => {
        const linked = (snapshot.outgoing ?? []).find(item => item.environmentId === host.environmentId)
        const healthy = hasHealthyFullAccessLink(snapshot, host.environmentId)
        const syncState = autoSyncStatuses[host.environmentId]
        const syncing = syncState?.phase === 'syncing'
        const statusDesc = syncing
          ? (zh ? '正在自动同步双向完全访问连接…' : 'Syncing bidirectional full-access link…')
          : healthy
            ? (zh ? '已自动同步 · 完全访问 · Bot 可直接跨机协作' : 'Auto-synced · Full access · cross-device Bots ready')
            : syncState?.phase === 'paused'
              ? (zh ? '已手动断开 · 点击右侧重新连接' : 'Unlinked · Click reconnect to sync again')
              : syncState?.lastError
                ? `${zh ? '同步失败：' : 'Sync failed: '}${syncState.lastError}`
                : (zh ? '全权在线设备 · 待建立持久连接' : 'Online full-access host · Ready to sync')
        return <SettingRow key={host.environmentId} label={host.label} description={statusDesc}>
          <div className="flex flex-wrap items-center gap-2">
            <Button
              size="sm"
              disabled={busy || syncing}
              onClick={() => void run(
                async () => {
                  await syncPeerLinkForEnvironment(host.environmentId, { force: true })
                  return peerLinksApi.list()
                },
                next => {
                  setSnapshot(next)
                  setStatus(zh ? `已与「${host.label}」同步双向连接` : `Synced bidirectional link with ${host.label}`)
                },
              )}
            >
              {healthy
                ? (zh ? '重新同步' : 'Resync')
                : syncState?.phase === 'paused'
                  ? (zh ? '重新连接' : 'Reconnect')
                  : (zh ? '立即同步' : 'Sync now')}
            </Button>
            {linked && <Button
              size="sm"
              variant="danger"
              disabled={busy}
              onClick={() => void run(
                async () => {
                  markPeerEnvironmentUnlinked(host.environmentId)
                  const result = await peerLinksApi.unlink(host.environmentId)
                  const registry = getSharedEnvironmentRegistry()
                  const primaryLocalId = runtimeSnapshot.primaryLocalEnvironmentId
                  const remoteSession = registry.getSupervisor(host.environmentId)?.getSession()
                  if (primaryLocalId && remoteSession) {
                    await remoteSession
                      .invokeRpc('kivio_peer_settings', {
                        action: { action: 'unlink', environment_id: primaryLocalId },
                      })
                      .catch(() => {})
                  }
                  return result
                },
                () => {
                  setSnapshot(cur => ({
                    ...cur,
                    outgoing: (cur.outgoing ?? []).filter(item => item.environmentId !== host.environmentId),
                  }))
                },
              )}
            >
              {zh ? '断开链接' : 'Unlink'}
            </Button>}
          </div>
        </SettingRow>
      })}
      {manualOutgoingLinks.map(link => (
        <SettingRow
          key={link.environmentId}
          label={`${link.label} · ${link.status}`}
          description={`${link.urls.join(' · ')} · ${link.access}`}
        >
          <Button
            size="sm"
            variant="danger"
            disabled={busy}
            onClick={() => void run(
              async () => {
                markPeerEnvironmentUnlinked(link.environmentId)
                return peerLinksApi.unlink(link.environmentId)
              },
              () => {
                setSnapshot(cur => ({
                  ...cur,
                  outgoing: (cur.outgoing ?? []).filter(item => item.environmentId !== link.environmentId),
                }))
              },
            )}
          >
            {zh ? '断开链接' : 'Unlink'}
          </Button>
        </SettingRow>
      ))}
      {snapshot.requests.map(request => <SettingRow key={request.id} label={request.hint || (zh ? '连接请求' : 'Connection request')}
        description={(zh ? '发起对话 ' : 'From conversation ') + (targets.find(t => t.id === request.thread)?.name || request.thread)}>
        <Button disabled={busy} onClick={() => { setRequestId(request.id); setInvitation(''); setPort('') }}>{zh ? '填写邀请' : 'Enter invitation'}</Button>
        <Button disabled={busy} onClick={() => void run(() => peerLinksApi.dismissRequest(request.id))}>{zh ? '拒绝' : 'Decline'}</Button>
      </SettingRow>)}
      {requested && <SettingRow label={zh ? '连接到目标设备' : 'Connect to target'} stack description={zh
        ? '输入目标设备生成的邀请。若使用不同的本机转发端口，请同时填写端口号。'
        : 'Enter the invitation from the target device. Fill in the forwarded local port if it differs from the target port.'}>
        <Input aria-label={zh ? '目标邀请' : 'Target invitation'} type="password" autoComplete="off" value={invitation} onChange={setInvitation} />
        <Input aria-label={zh ? '本机转发端口' : 'Local forwarded port'} placeholder={zh ? '本机转发端口（选填）' : 'Local forwarded port (optional)'} type="number" min={1} max={65535} value={port} onChange={setPort} />
        <Button disabled={busy || !invitation.trim() || Boolean(port && (!Number.isInteger(Number(port)) || +port < 1 || +port > 65535))}
          onClick={() => void run(() => peerLinksApi.connectLegacy(requested.id, invitation, port ? Number(port) : null), result => {
            setInvitation(''); setRequestId('')
            setStatus(result.notified ? (zh ? '已连接并通知发起对话' : 'Connected and notified the requesting conversation')
              : (zh ? '已连接。发起对话可查询环境列表。' : 'Connected. The requesting conversation can list its environments.'))
          })}>{zh ? '批准连接' : 'Approve connection'}</Button>
      </SettingRow>}
      {snapshot.incoming.map(link => <div key={link.id}>
        <SettingRow label={link.name} description={link.paired ? (zh ? '已连接，可提交任务' : 'Connected and may submit tasks') : (zh ? '等待配对' : 'Waiting for pairing')}>
          <Button disabled={busy} onClick={() => void run(() => peerLinksApi.revokeIncoming(link.id), () => {
            if (issued?.id === link.id) setIssued(null)
          })}>
            {zh ? '撤销' : 'Revoke'}
          </Button>
        </SettingRow>
        {link.repeatable_task && <SettingRow label={zh ? '预先授权的任务' : 'Preapproved task'} stack><pre className="custom-scrollbar max-h-64 overflow-auto whitespace-pre-wrap break-words">{link.repeatable_task}</pre></SettingRow>}
        {link.tasks.map(task => <SettingRow key={task.id} label={task.title || (zh ? '待审阅任务' : 'Task for review')} stack
          description={zh ? '批准后按所示目标运行，发起方可读取结果或取消任务。' : 'Approval runs this task on the requested target and allows the sender to read its result or cancel it.'}>
          <pre className="custom-scrollbar max-h-64 overflow-auto whitespace-pre-wrap break-words">{task.text}</pre>
          {(task.route || task.execution) && <dl>
            {Object.entries({ ...task.route, ...task.execution }).filter(([, value]) => value != null).map(([key, value]) =>
              <div key={key}><dt>{targetLabels[key] ?? key}</dt><dd>{value}</dd></div>)}
          </dl>}
          {task.output_schema && <div>
            <p>{zh ? '要求返回的 JSON 结构' : 'Requested JSON result schema'}</p>
            <pre className="custom-scrollbar max-h-64 overflow-auto whitespace-pre-wrap break-words">{JSON.stringify(task.output_schema, null, 2)}</pre>
          </div>}
          <div className="flex gap-2">
            <Button disabled={busy} onClick={() => void run(() => peerLinksApi.decideTask(link.id, task.id, true))}>{zh ? '批准运行' : 'Approve and run'}</Button>
            <Button disabled={busy} onClick={() => void run(() => peerLinksApi.decideTask(link.id, task.id, false))}>{zh ? '拒绝任务' : 'Decline task'}</Button>
          </div>
        </SettingRow>)}
      </div>)}
      <details className="pt-2">
        <summary className="cursor-pointer select-none text-xs font-medium text-[var(--text-muted)]">
          {zh ? '手动配对与高级连接（5 分钟配对码 / 回环邀请）' : 'Manual pairing & advanced links (5m pairing code / loopback invitation)'}
        </summary>
        <div className="mt-2 space-y-2">
          <SettingRow
            stack
            label={zh ? '生成本机持久 Peer 配对码（5 分钟有效）' : 'Generate persistent Peer pairing code (5m TTL)'}
            description={
              zh
                ? '配对码 5 分钟内有效。授予完全访问后，对端 Bot 可以直接向本机 Bot 提问和委派任务，无需逐次确认。'
                : 'The code expires in 5 minutes. Full access lets Bots on the other host contact and delegate to your Bots without per-request review.'
            }
          >
            <div className="flex flex-wrap items-center gap-2">
              <Select
                ariaLabel={zh ? '授予权限上限' : 'Granted access ceiling'}
                value={peerInviteAccess}
                onChange={setPeerInviteAccess}
                options={[
                  { value: 'full_access', label: zh ? '完全访问 (Full Access)' : 'Full access' },
                  { value: 'workspace_write', label: zh ? '工作区读写' : 'Workspace write' },
                  { value: 'approval_required', label: zh ? '需审阅' : 'Approval required' },
                  { value: 'read_only', label: zh ? '只读' : 'Read-only' },
                ]}
                disabled={busy}
              />
              <Button
                disabled={busy}
                onClick={() =>
                  void run(
                    () => peerLinksApi.invite({ access: peerInviteAccess }),
                    result => {
                      setPeerInviteIssued(result)
                      setStatus(zh ? '已生成 Peer 配对码' : 'Peer pairing code generated')
                    },
                  )
                }
              >
                {zh ? '生成 Peer 配对码' : 'Generate peer code'}
              </Button>
            </div>
            {peerInviteIssued?.invitation && (
              <div className="space-y-2 pt-1">
                <div className="flex flex-wrap items-center gap-2">
                  <Input
                    className="w-56 max-w-full"
                    mono
                    readOnly
                    aria-label={zh ? '生成的 Peer 配对码' : 'Generated peer pairing code'}
                    value={peerInviteIssued.invitation}
                    onChange={() => {}}
                    onFocus={event => event.target.select()}
                  />
                  <Button
                    size="sm"
                    disabled={busy}
                    onClick={() =>
                      void run(
                        () => navigator.clipboard.writeText(peerInviteIssued.invitation),
                        () => setStatus(zh ? 'Peer 配对码已复制' : 'Peer pairing code copied'),
                      )
                    }
                  >
                    {zh ? '复制配对码' : 'Copy code'}
                  </Button>
                </div>
                {peerInviteIssued.urls && peerInviteIssued.urls.length > 0 && (
                  <p className="text-xs text-[var(--text-muted)]">
                    {zh ? '本机可达 URL：' : 'Reachable URLs: '}
                    {peerInviteIssued.urls.join(' · ')}
                  </p>
                )}
              </div>
            )}
          </SettingRow>
          <SettingRow
            stack
            label={zh ? '添加持久跨机 Peer 链接（30 天滑动有效期）' : 'Add persistent Peer Link (30-day sliding TTL)'}
            description={
              zh
                ? '支持 HTTPS、Kivio Link 隧道和 Tailscale。完全访问下，本机 Bot 可直接联系对端 Bot，答复自动回到发起话题。'
                : 'Use HTTPS, Kivio Link or Tailscale. With full access, Bots can contact remote Bots and receive replies in the original topic.'
            }
          >
            <div className="flex flex-wrap items-center gap-2">
              <Input
                className="w-60 max-w-full"
                mono
                aria-label={zh ? '目标主机 URL' : 'Peer host URL'}
                placeholder="https://..."
                value={peerUrl}
                onChange={setPeerUrl}
                disabled={busy}
              />
              <Input
                className="w-40 max-w-full"
                type="password"
                autoComplete="off"
                aria-label={zh ? 'Peer 配对码' : 'Peer pairing code'}
                placeholder={zh ? '配对码' : 'Pairing code'}
                value={peerCode}
                onChange={setPeerCode}
                disabled={busy}
              />
              <Select
                ariaLabel={zh ? '权限上限' : 'Access ceiling'}
                value={peerAccess}
                onChange={setPeerAccess}
                options={[
                  { value: 'full_access', label: zh ? '完全访问 (Full Access)' : 'Full access' },
                  { value: 'workspace_write', label: zh ? '工作区读写' : 'Workspace write' },
                  { value: 'approval_required', label: zh ? '需审阅' : 'Approval required' },
                  { value: 'read_only', label: zh ? '只读' : 'Read-only' },
                ]}
                disabled={busy}
              />
              <Button
                disabled={busy || !peerUrl.trim() || !peerCode.trim()}
                onClick={() =>
                  void run(
                    () =>
                      peerLinksApi.link({
                        url: peerUrl.trim(),
                        pairingCode: peerCode.trim(),
                        access: peerAccess,
                      }),
                    result => {
                      setPeerUrl('')
                      setPeerCode('')
                      setSnapshot(cur => ({
                        ...cur,
                        outgoing: [
                          ...(cur.outgoing ?? []).filter(
                            item => item.environmentId !== result.link.environmentId,
                          ),
                          result.link,
                        ],
                      }))
                      setStatus(zh ? '持久 Peer 链接已建立' : 'Persistent peer link established')
                    },
                  )
                }
              >
                {zh ? '建立持久链接' : 'Link peer'}
              </Button>
            </div>
          </SettingRow>
          <SettingRow label={zh ? '单对话回环邀请（1 小时有效）' : 'Conversation for incoming tasks'} stack
            description={zh ? '仅限通过本机端口转发连接单个顶层对话；邀请五分钟有效，连接一小时有效。' : 'Connect through an authenticated local port forward for a single top-level conversation. Invitations last five minutes and links last one hour.'}>
            <div className="flex flex-wrap gap-2">
              <Select ariaLabel={zh ? '目标对话' : 'Target conversation'} value={thread} onChange={setThread}
                options={[{ value: '', label: zh ? '选择对话' : 'Choose a conversation' }, ...targets.map(t => ({ value: t.id, label: t.name }))]} />
            </div>
            <TextArea aria-label={zh ? '预先授权的任务' : 'Preapproved task'} value={repeatableTask} onChange={setRepeatableTask}
              placeholder={zh ? '可选：填写允许对方重复运行的完整任务。其他任务逐次审阅。' : 'Optional exact task the sender can run repeatedly. Other tasks require review.'} />
            <div>
              <Button disabled={!thread || busy} onClick={() => void run(() => peerLinksApi.invite({ thread, repeatableTask: repeatableTask.trim() ? repeatableTask : null }), setIssued)}>
                {zh ? '生成邀请' : 'Create invitation'}
              </Button>
            </div>
          </SettingRow>
          {issued && <SettingRow label={zh ? '私人邀请' : 'Private invitation'} stack description={zh
            ? `将源设备上的回环端口通过已认证的隧道转发到本机 127.0.0.1:${issued.port ?? ''}。仅在源设备的连接设置中粘贴邀请。`
            : `Forward a loopback port on the source device through an authenticated tunnel to 127.0.0.1:${issued.port ?? ''} here. Paste the invitation in connection settings on the source device.`}>
            <Input readOnly type="password" value={issued.invitation} aria-label={zh ? '私人邀请' : 'Private invitation'} onChange={() => {}} onFocus={event => event.target.select()} autoComplete="off" />
            <Button disabled={busy} onClick={() => void run(() => navigator.clipboard.writeText(issued.invitation),
              () => setStatus(zh ? '邀请已复制' : 'Invitation copied'))}>
              {zh ? '复制邀请' : 'Copy invitation'}
            </Button>
          </SettingRow>}
        </div>
      </details>
      {status && <p role="status" className="kv-row-desc">{status}</p>}
    </>}
  </SettingsGroup>
}
