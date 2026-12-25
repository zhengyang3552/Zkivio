import { useEffect, useMemo, useRef, useState } from 'react'
import {
  ArrowUpRight, CalendarClock, ChevronRight, CircleAlert, CircleCheck, CircleHelp, Inbox, LayoutGrid,
  MessageSquare, MessagesSquare, RefreshCw, ShieldCheck, X, type LucideIcon,
} from 'lucide-react'
import { editorIntent } from './editorIntent'
import './DeviceWorkbench.css'
import { i18n } from '../components/i18n'
import { formatRelativeTime } from './sessionLibrary/format'
import { scheduleSummary } from './scheduledTasks/scheduleSummary'
import { DeviceEmblem, DeviceGlyph } from '../components/DeviceGlyph'
import { DeviceBotAvatar } from './bots/DeviceBotAvatar'
import { Button, IconButton } from '../components/Button'
import {
  botCommands,
  getSharedEnvironmentRegistry,
  scopedEntityKey, type ShellBotRow,
} from '../environment-runtime/public/index'
import { SearchInput } from '../settings/public/controls'
import { notifyError } from '../components/appNoticeStore'
import { workbenchBots, type BotEndpoint } from './bots/crossDeviceDelivery'
import { CrossDeviceBots } from './bots/crossDeviceBots'
import { noticeLabel, useDeviceNotices, type DeviceNotice } from './deviceNotifications'
import { observeDeviceWorkbench, type DeviceDirectory, type DeviceTask } from './DeviceWorkbenchData'

export interface DeviceWorkbenchTarget {
  environmentId: string
  kind: 'conversation' | 'project' | 'set' | 'bot' | 'schedule'
  id: string
  homeConversationId?: string
  botPanel?: 'bot_items' | 'bot_memory' | 'bot_settings'
}

type Props = {
  initialBot?: BotEndpoint
  initialInbox?: boolean
  lang: string
  onClose: () => void
  onNavigate: (target: DeviceWorkbenchTarget) => void
}

interface DirectoryRow {
  key: string
  label: string
  host: DeviceDirectory
  icon?: LucideIcon
  bot?: ShellBotRow
  updatedAt?: number
  muted?: boolean
  color?: string | null
  failed?: boolean
  target: DeviceWorkbenchTarget
  detail?: string
  badge?: string
  notice?: DeviceNotice
  available: boolean
}

function taskLabel(task: DeviceTask, zh: boolean) {
  if (task.live) return task.live === 'running' ? 'Running' : 'Queued'
  if (task.lastRunStatus === 'failed') return zh ? '上次失败' : 'Last run failed'
  if (task.lastRunStatus === 'interrupted') return zh ? '已中断' : 'Interrupted'
  if (task.status === 'completed') return zh ? '已完成' : 'Completed'
  if (!task.enabled) return zh ? '已暂停' : 'Paused'
  return zh ? '已启用' : 'Enabled'
}

function threadTime(raw: number | string) {
  const value = typeof raw === 'string' ? Date.parse(raw) / 1000 : raw
  if (!Number.isFinite(value) || value <= 0) return 0
  return value > 1e12 ? value / 1000 : value
}

function buildRows(devices: DeviceDirectory[], zh: boolean, feeds: ReturnType<typeof useDeviceNotices>['feeds']) {
  const lang = zh ? 'zh' : 'en'
  const inbox: DirectoryRow[] = []
  const notices: DirectoryRow[] = []
  const earlier: DirectoryRow[] = []
  const bots: DirectoryRow[] = []
  const projects: DirectoryRow[] = []
  const tasks: DirectoryRow[] = []
  const threads: DirectoryRow[] = []
  for (const host of devices) {
    const { environmentId, snapshot } = host
    const titles = new Map(snapshot?.threads.map(t => [t.id, t.title]))
    const running = new Set(snapshot?.threads.filter(t => t.status === 'running' && t.botId).map(t => t.botId))
    const untitled = zh ? '未命名对话' : 'Untitled conversation'
    const notified = new Set<string>()
    const attention = new Set<string>()
    for (const notice of feeds.get(environmentId)?.items ?? []) {
      const { conversationId: id, kind } = notice
      const actionable = kind === 'question' || kind === 'approval'
      if (notice.read && actionable) continue
      if (!notice.read) {
        notified.add(id)
        if (actionable) attention.add(JSON.stringify([id, kind]))
      }
      const failed = kind === 'failed' || kind === 'interrupted'
      const list = notice.read ? earlier : notices
      list.push({
        key: scopedEntityKey(environmentId, 'notice:' + notice.id), host, notice, failed,
        label: titles.get(id) || notice.title || untitled, available: host.online, muted: notice.read,
        badge: noticeLabel(notice, zh), updatedAt: notice.createdAt,
        detail: host.label + ' · ' + formatRelativeTime(Math.floor(notice.createdAt / 1000), i18n[lang]),
        icon: failed ? CircleAlert : kind === 'question' ? CircleHelp : kind === 'approval' ? ShieldCheck : CircleCheck,
        target: { environmentId, kind: 'conversation', id },
      })
    }
    const pendingIds = new Set<string>()
    for (const request of host.pending) {
      const { conversationId: id, runId, interactionId, kind } = request
      const key = JSON.stringify([environmentId, id, runId, interactionId, kind])
      if (pendingIds.has(key) || attention.has(JSON.stringify([id, kind === 'input' ? 'question' : 'approval']))) continue
      pendingIds.add(key)
      const approval = kind === 'approval' ? (zh ? '工具审批' : 'Tool approval') : (zh ? '会话授权' : 'Session consent')
      inbox.push({
        key, host, label: titles.get(id) || untitled, icon: kind === 'input' ? CircleHelp : ShieldCheck,
        badge: kind === 'input' ? (zh ? '等待回答' : 'Question') : approval, available: host.online,
        target: { environmentId, kind: 'conversation', id },
      })
    }
    for (const project of snapshot?.projects ?? []) {
      if (project.archivedAt != null) continue
      projects.push({
        key: scopedEntityKey(environmentId, 'project:' + project.id),
        target: { environmentId, kind: 'project', id: project.id },
        host, color: project.color, available: host.ready, label: project.name, detail: project.workspaceRoot,
      })
    }
    for (const bot of snapshot?.bots ?? []) {
      const row: DirectoryRow = {
        key: scopedEntityKey(environmentId, 'bot:' + bot.id),
        target: { environmentId, kind: 'bot', id: bot.id, homeConversationId: bot.homeConversationId ?? undefined },
        label: bot.name, host, bot, available: host.ready,
        badge: !host.ready ? undefined : bot.paused ? (zh ? '已暂停' : 'Paused')
          : bot.runningCount || running.has(bot.id) ? 'Running' : bot.workingCount ? 'Working'
            : bot.unseenItemActivity ? (zh ? '有更新' : 'New activity') : undefined,
      }
      bots.push(row)
      if (host.ready && bot.needsYouCount) {
        inbox.push({ ...row, target: { ...row.target, botPanel: 'bot_items' }, badge: zh ? `${bot.needsYouCount} 个待办` : `Needs you · ${bot.needsYouCount}` })
      }
    }
    for (const task of host.tasks) {
      const row: DirectoryRow = {
        key: scopedEntityKey(environmentId, 'task:' + task.id),
        target: { environmentId, kind: 'schedule', id: task.id },
        label: task.name, host, icon: CalendarClock, failed: !task.live && (task.lastRunStatus === 'failed' || task.lastRunStatus === 'interrupted'),
        available: host.online, badge: taskLabel(task, zh),
        muted: !task.live && (!task.enabled || task.status === 'completed'),
        detail: task.schedule?.kind === 'fileWatch' ? i18n[lang].chatSchedulesFileWatch
          : task.schedule && scheduleSummary(task.schedule, i18n[lang], lang),
      }
      tasks.push(row)
      if (row.failed) inbox.push(row)
    }
    for (const thread of snapshot?.threads ?? []) {
      if (thread.archived || thread.archivedAt != null || thread.lineage?.relationshipToParent === 'subagent') continue
      const row: DirectoryRow = {
        key: scopedEntityKey(environmentId, 'thread:' + thread.id),
        target: { environmentId, kind: 'conversation', id: thread.id },
        updatedAt: threadTime(thread.updatedAt),
        label: thread.title || untitled, host, icon: MessageSquare, available: host.ready,
        badge: host.ready && thread.status === 'running' ? 'Running' : undefined,
      }
      threads.push(row)
      if (host.ready && thread.unread && !notified.has(thread.id)) inbox.push({ ...row, badge: zh ? '未读' : 'Unread' })
    }
  }

  for (const list of [notices, earlier, threads]) list.sort((a, b) => (b.updatedAt ?? 0) - (a.updatedAt ?? 0))
  return { notices, earlier, inbox, projects, bots, tasks, threads }
}

type Tab = 'directory' | 'inbox' | 'tasks' | 'collaboration'

export function DeviceWorkbench({ lang, onClose, onNavigate, initialBot, initialInbox }: Props) {
  const zh = lang.startsWith('zh')
  const dialog = useRef<HTMLDialogElement>(null)
  const observer = useRef<ReturnType<typeof observeDeviceWorkbench>>()
  const [devices, setDevices] = useState<DeviceDirectory[]>([])
  const [tab, setTab] = useState<Tab>(initialBot ? 'collaboration' : initialInbox ? 'inbox' : 'directory')
  const [openedCollaboration, setOpenedCollaboration] = useState(!!initialBot)
  const opening = useRef<DeviceWorkbenchTarget>()
  async function openEntry(target: DeviceWorkbenchTarget) {
    if (target.kind !== 'bot' || target.homeConversationId) {
      opening.current = undefined
      return onNavigate(target)
    }
    if (opening.current?.environmentId === target.environmentId && opening.current.id === target.id) return
    opening.current = target
    try {
      const { conversation } = await botCommands(target.environmentId, target.id).openHome()
      if (opening.current === target) onNavigate({ ...target, homeConversationId: conversation.id })
    } catch {
      if (opening.current === target) notifyError(zh ? '无法打开该设备上的 Bot 主话题。' : 'Cannot open the Bot home on this device.')
    } finally {
      if (opening.current === target) opening.current = undefined
    }
  }
  const [query, setQuery] = useState('')
  const [limit, setLimit] = useState(50)

  useEffect(() => {
    const node = dialog.current
    if (node && !node.open) node.showModal?.()
    const registry = getSharedEnvironmentRegistry()
    const monitor = observeDeviceWorkbench(registry, setDevices)
    observer.current = monitor
    return () => {
      opening.current = undefined
      monitor.dispose()
      node?.close?.()
    }
  }, [])

  const { inbox: center, feeds } = useDeviceNotices()
  const [marking, setMarking] = useState(false)
  const rows = useMemo(() => buildRows(devices, zh, feeds), [devices, zh, feeds])
  const allDeviceIds = useMemo(() => devices.map(device => device.environmentId), [devices])
  const availableBots = useMemo(() => workbenchBots(devices), [devices])
  const term = query.trim().toLowerCase()
  const visible = (row: DirectoryRow) =>
    (!term || [row.host.label, row.label, row.detail, row.badge].some(value => value?.toLowerCase().includes(term)))
  const inbox = rows.inbox.filter(visible)
  const notices = rows.notices.filter(visible)
  const count = notices.length + inbox.length
  const notificationTitle = zh ? '未读通知' : 'Notifications'
  async function markShown() {
    if (!center || marking) return
    setMarking(true)
    const visibleNotices = notices.slice(0, limit)
    const writes = devices.flatMap(host => {
      const ids = visibleNotices.filter(row => row.host === host).map(row => row.notice!.id)
      return ids.length ? [center.mark(host.environmentId, ids)] : []
    })
    const results = await Promise.allSettled(writes)
    if (results.some(result => result.status === 'rejected')) notifyError(zh ? '部分通知未能标为已读。' : 'Some notifications could not be marked as read.')
    setMarking(false)
  }
  const sections: [string, DirectoryRow[]][] = tab === 'inbox' ? [
    [notificationTitle, notices], [zh ? '待处理' : 'Inbox', inbox], [zh ? '已读' : 'Earlier', rows.earlier.filter(visible)],
  ]
    : tab === 'tasks' ? [[zh ? '定时任务' : 'Scheduled tasks', rows.tasks.filter(visible)]]
    : [[zh ? 'Bot' : 'Bots', rows.bots.filter(visible)], [zh ? '项目' : 'Projects', rows.projects.filter(visible)],
      [zh ? '最近对话' : 'Recent conversations', rows.threads.filter(visible)]]
  const title = zh ? '多设备工作台' : 'Device workbench'
  const tabs: [Tab, string, LucideIcon][] = [
    ['directory', zh ? '目录' : 'Directory', LayoutGrid],
    ['inbox', (zh ? '待处理' : 'Inbox'), Inbox],
    ['tasks', zh ? '任务' : 'Tasks', CalendarClock],
    ['collaboration', zh ? '协作' : 'Collaborate', MessagesSquare],
  ]
  const loading = devices.some(device => device.loading)
  const partial = devices.some(device => device.partial)
  const online = devices.filter(device => device.online).length
  const hasMore = sections.some(([, items]) => items.length > limit)
  const empty = sections.every(([, items]) => !items.length)

  const all = zh ? '全部设备' : 'All devices'
  const collab = tab === 'collaboration'
  const names = { directory: all, tasks: zh ? '定时任务' : 'Scheduled tasks',
    collaboration: zh ? '跨设备协作' : 'Bot collaboration', inbox: zh ? '待处理' : 'Inbox' }
  return (
    <dialog ref={dialog} aria-label={title} className="kv-modal device-workbench"
      data-tauri-drag-region="false"
      onMouseDown={event => {
        if (event.target !== event.currentTarget) return
        const box = event.currentTarget.getBoundingClientRect()
        if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) onClose()
      }}
      onCancel={event => { event.preventDefault(); onClose() }}>
      <div className="dw-frame">
        <header className="dw-title">
          <span className="dw-symbol"><DeviceGlyph size={22} /></span>
          <h2>{title}</h2>
        </header>
        <div className="dw-actions">
          <span className="dw-status"><i data-live={online > 0} />{online}/{devices.length} {zh ? '在线' : 'online'}</span>
          <IconButton variant="ghost" size="sm" label={zh ? '刷新' : 'Refresh'} onClick={() => { observer.current?.refresh(); center?.refresh() }}>
            <RefreshCw size={15} className={loading ? 'animate-spin' : ''} />
          </IconButton>
          <IconButton variant="ghost" size="sm" label={zh ? '关闭' : 'Close'} onClick={onClose}><X size={17} /></IconButton>
        </div>
        <nav className="dw-nav" aria-label={zh ? '视图' : 'View'}>
          {tabs.map(([id, text, Icon]) => (
            <button key={id} type="button" className="dw-choice" aria-pressed={tab === id}
              aria-label={id === 'inbox' && count ? text + ' · ' + count : text}
              onClick={() => {
                opening.current = undefined
                if (id === 'collaboration') setOpenedCollaboration(true)
                setTab(id)
                setLimit(50)
              }}>
              <Icon size={16} strokeWidth={1.8} aria-hidden="true" />{text}
              {id === 'inbox' && count > 0 && <span className="dw-count">{count}</span>}
            </button>
          ))}
        </nav>
        <div className="dw-devices custom-scrollbar" role="group" aria-label={zh ? '设备' : 'Devices'}>
          <h3>{zh ? '连接状态' : 'Connections'}</h3>
          {devices.map(host => {
            const issue = host.syncFailed ? (zh ? '目录同步失败，点刷新重试' : 'Directory sync failed. Refresh to retry')
              : host.probeFailed ? (zh ? '探测未响应' : 'Probe unanswered') : ''
            const status = !host.online ? (zh ? '离线' : 'Offline')
              : issue || (host.ready ? (zh ? '在线' : 'Online') : (zh ? '同步中' : 'Syncing'))
            const route = host.route && {
              PrimaryLocal: zh ? '本机' : 'Local', KivioLink: 'Link', Ssh: 'SSH', Direct: zh ? '直连' : 'Direct',
            }[host.route]
            const detail = [issue, route, host.serverVersion,
              host.roundTripMs !== undefined ? host.roundTripMs + ' ms' : '',
            ].filter(Boolean).join(' · ')
            const files = host.workspaceWatch === undefined ? '' : host.workspaceWatch
              ? (zh ? '支持文件实时更新' : 'Live file updates')
              : (zh ? '当前连接未开放文件实时更新' : 'Live file updates unavailable on this connection')
            const content = <>
              <DeviceEmblem
                environmentId={host.environmentId}
                allIds={allDeviceIds}
                online={host.online}
                size={22}
              />
              <span className="min-w-0">
                <span className="block truncate">{host.label}</span>
                {detail && <span className="dw-connection block truncate">{detail}</span>}
              </span>
              <span className="dw-status" title={status}>
                <i data-live={host.ready && !issue} /><span className="sr-only">{status}</span>
              </span>
            </>
            const name = [host.label, !issue && status, detail, files, host.snapshotAt && new Date(host.snapshotAt).toLocaleString()]
              .filter(Boolean).join(' · ')
            return <div className="dw-choice" key={host.environmentId} title={name}>{content}</div>
          })}
        </div>
        <div className="dw-body">
          <div className="dw-heading">
            <h3 title={names[tab]}>{names[tab]}</h3>
            {!collab && (
              <SearchInput value={query} onChange={value => { setQuery(value); setLimit(50) }}
                placeholder={zh ? '搜索设备和条目' : 'Search…'}
                aria-label={zh ? '搜索设备和条目' : 'Search devices and items'} clearLabel={zh ? '清除' : 'Clear'} />
            )}
          </div>
          {/* Retain the draft and any in-flight receipt for this dialog across tab changes. */}
          {openedCollaboration && <div hidden={!collab} className="dw-scroll custom-scrollbar">
            <CrossDeviceBots initialBot={initialBot} zh={zh} bots={availableBots}
              onOpen={(environmentId, id) => onNavigate({ environmentId, kind: 'conversation', id })} />
          </div>}
          {!collab && <div key={JSON.stringify([tab, term])} className="dw-scroll custom-scrollbar">
            {devices.filter(host => !host.online && host.snapshotAt).map(host =>
              <p key={host.environmentId} className="dw-note">
                {host.label} · {zh ? '快照时间' : 'Snapshot'} {new Date(host.snapshotAt!).toLocaleString(zh ? 'zh-CN' : 'en-US')}
              </p>)}
            {partial && <p role="status" className="dw-note">
              {zh ? '部分设备未返回完整数据，可以刷新重试。' : 'Some devices returned incomplete data. Refresh to retry.'}
            </p>}
            {sections.map(([label, items]) => items.length > 0 && (
              <section key={label} className="dw-group">
                <h4>{label}<span>{items.length}</span>
                  {items === notices && <Button size="sm" variant="ghost" disabled={marking} onClick={() => void markShown()}>
                    {zh ? '标为已读' : 'Mark as read'}
                  </Button>}
                </h4>
                {items.slice(0, limit).map(({ key, label: name, host, detail, icon: Icon, badge, target, available, bot, color, failed, muted, updatedAt, notice }) => (
                  <button key={key} type="button" disabled={!available} onClick={() => void openEntry(target)}
                    {...(target.kind === 'conversation' || target.kind === 'project' || target.kind === 'set' ? editorIntent(target.environmentId) : {})}
                    className="dw-entry" data-kind={target.kind} data-notification={notice?.kind} data-failed={failed} data-muted={muted}>
                    <span className="dw-item-icon" aria-hidden="true">
                      {bot ? <DeviceBotAvatar bot={bot} /> : Icon ? <Icon size={17} strokeWidth={1.8} /> :
                        <svg width="26" height="24" viewBox="0 0 26 24" fill="currentColor" style={{ color: color || undefined }}>
                          <path d="M1 6a3 3 0 0 1 3-3h6l3 3h9a3 3 0 0 1 3 3v9a3 3 0 0 1-3 3H4a3 3 0 0 1-3-3Z"/>
                          <path d="M1 10h24v8a3 3 0 0 1-3 3H4a3 3 0 0 1-3-3Z" fill="var(--theme-surface)" opacity=".32" />
                        </svg>}
                    </span>
                    <span className="dw-item-title">
                      <span className="block truncate" title={name}>{name}</span>
                      {detail && <span className="dw-path" title={detail}><bdi>{detail}</bdi></span>}
                    </span>
                    {badge ? <span className="dw-badge">{badge}</span> : updatedAt ? (
                      <span className="dw-time">{formatRelativeTime(updatedAt, zh ? i18n.zh : i18n.en)}</span>
                    ) : null}
                    {devices.length > 1 && (
                      <span className="dw-owner">
                        <DeviceEmblem
                          environmentId={host.environmentId}
                          allIds={allDeviceIds}
                          label={host.label}
                          online={host.online}
                          size={18}
                        />
                      </span>
                    )}
                    {available && (tab === 'inbox' ? <ArrowUpRight size={14} /> : <ChevronRight size={14} />)}
                  </button>
                ))}
              </section>
            ))}
            {hasMore && <Button size="sm" variant="ghost" fullWidth onClick={() => setLimit(limit + 100)}>
              {zh ? '显示更多' : 'Show more'}
            </Button>}
            {empty && <div role="status" className="dw-empty">
              {loading ? <RefreshCw className="animate-spin" size={22} /> : tab === 'tasks' ? <CalendarClock size={26} /> : <Inbox size={26} />}
              {loading ? (zh ? '正在同步…' : 'Syncing…') : term ? (zh ? '没有匹配的条目' : 'No matching items')
                : tab === 'inbox' ? (zh ? '暂无待处理事项' : 'Your inbox is clear')
                  : tab === 'tasks' ? (zh ? '暂无定时任务' : 'No scheduled tasks') : (zh ? '暂无可显示的条目' : 'No items to show')}
            </div>}
          </div>}
        </div>
      </div>
    </dialog>
  )
}
