import { createContext, useContext, useEffect, useState, useSyncExternalStore } from 'react'
import { listen } from '@tauri-apps/api/event'
import { hostKivioLinkApi, safeIsTauriRuntime, type KivioLinkHostSnapshot } from '../../api/environmentContracts'
import { isRemoteWebSession } from '../../api/remoteBridge'
import { closeBrowserNotices, pruneBrowserPush } from '../../api/browserPush'
import { hostPush, observeBrowserPush, type PushAddress } from './devicePush'
import { deviceLabels } from '../../components/deviceLabels'
import { dismissNotice, publishNotice } from '../../components/appNoticeStore'
import {
  getSharedEnvironmentRegistry, invokeOnEnvironment, scopedEntityKey, showDeviceNotification,
  type EnvironmentRegistry, type EnvironmentRpcSession,
} from '../../environment-runtime/public/index'
import type { DeviceWorkbenchTarget } from './DeviceWorkbench'
import { isChatWindowViewing } from '../notificationView'

const changed = 'device-notifications-changed'
const labels = {
  completed: ['回复完成', 'Reply ready'],
  failed: ['运行失败', 'Run failed'],
  interrupted: ['运行中断', 'Interrupted'],
  approval: ['等待审批', 'Approval needed'],
  question: ['等待回答', 'Question'],
}

export interface DeviceNotice {
  id: string
  conversationId: string
  kind: keyof typeof labels
  createdAt: number
  title?: string
  read: boolean
}

interface HostFeed {
  items: DeviceNotice[]
  unread: number
  notificationsEnabled: boolean
}

export const noticeLabel = (notice: DeviceNotice, zh: boolean) => labels[notice.kind][zh ? 0 : 1]

type NoticeTarget = Pick<DeviceNotice, 'id' | 'conversationId'> & { environmentId: string }

type Viewer = {
  environmentId: string
  conversationId?: string
  zh: boolean
  navigate: (target: DeviceWorkbenchTarget) => void
}

const empty = { feeds: new Map<string, HostFeed>(), unread: 0 }

// The host owns read state. This bounded, origin-local list only arbitrates OS
// alerts between tabs. Never put titles, message text or auth data in storage.
async function claimAlert(key: string) {
  const claim = () => {
    try {
      const storage = 'kivio:device-alerts:1'
      const ids: string[] = JSON.parse(localStorage.getItem(storage) ?? '[]')
      if (ids.includes(key)) return false
      localStorage.setItem(storage, JSON.stringify([...ids.slice(-199), key]))
    } catch { /* A private window still has per-session deduplication. */ }
    return true
  }
  return navigator.locks ? navigator.locks.request('kivio:device-alerts', claim) : claim()
}

export function createDeviceInbox() {
  let viewer: Viewer | undefined
  let snapshot = empty
  const listeners = new Set<() => void>()
  const observers = new Map<string, ReturnType<typeof observe>>()

  // A notification can only identify an inbox entry, never a route. Resolve
  // its actual conversation on the owning, authenticated host after startup.
  let opening: PushAddress | undefined
  function openRequested() {
    if (!viewer || !opening) return
    const { environmentId, id } = opening
    const feed = observers.get(environmentId)?.feed()
    if (!feed) return
    opening = undefined
    const notice = feed.items.find(n => n.id === id)
    if (notice) viewer.navigate({ kind: 'conversation', environmentId, id: notice.conversationId })
  }

  function publish() {
    const feeds = new Map<string, HostFeed>()
    let unread = 0
    for (const [id, observer] of observers) {
      const feed = observer.feed()
      if (!feed) continue
      feeds.set(id, feed)
      unread += feed.unread
    }
    snapshot = { feeds, unread }
    for (const listener of listeners) listener()
  }

  function observe(environmentId: string, session: EnvironmentRpcSession | null, name: () => string) {
    let feed: HostFeed | undefined
    let retired = false
    let syncing = false
    let again = false
    let marking = false
    let latest = 0
    const alerts = new Map<string, () => void>()
    const push = hostPush(environmentId)

    async function alertUser(item: DeviceNotice) {
      // Only the worker posts system notifications for subscribed web clients.
      if (push.active()) return
      const key = scopedEntityKey(environmentId, item.id)
      if (!await claimAlert(key) || retired || !viewer || !feed?.items.some(n => n.id === item.id && !n.read)) return
      const body = noticeLabel(item, viewer.zh)
      const open = () => {
        if (!retired) viewer?.navigate({ environmentId, kind: 'conversation', id: item.conversationId })
      }
      if (isChatWindowViewing()) {
        if (viewer.environmentId === environmentId && viewer.conversationId === item.conversationId) return
        const id = 'device-notice:' + key
        const close = () => {
          clearTimeout(timer)
          dismissNotice(id)
          alerts.delete(item.id)
        }
        const timer = window.setTimeout(close, 6000)
        alerts.set(item.id, close)
        publishNotice({
          id, tone: item.kind === 'completed' ? 'success' : 'info', message: name() + ' · ' + body,
          actionLabel: viewer.zh ? '打开对话' : 'Open conversation', onAction: () => { close(); open() },
        })
        return
      }
      // Keep the lock screen free of conversation titles, tool data and prompts.
      const title = 'Kivio · ' + name()
      const target = { environmentId, conversationId: item.conversationId, id: item.id }
      if (await showDeviceNotification(title, body, target) || retired
        || typeof Notification === 'undefined' || Notification.permission !== 'granted') return
      const notification = new Notification(title, { body, tag: key })
      alerts.set(item.id, () => notification.close())
      notification.onclose = () => alerts.delete(item.id)
      notification.onclick = () => {
        notification.close()
        if (retired) return
        window.focus()
        open()
      }
    }

    async function mark(ids: string[]) {
      if (!ids.length || retired) return
      await invokeOnEnvironment(environmentId, 'device_notifications_read', { ids })
      void refresh()
    }

    let reportedViewedCid: string | null = null
    let viewLeaseTimer: number | undefined

    function syncRemoteViewLease(forceSend = false) {
      if (!session || typeof session.sendFrame !== 'function') return
      const activeCid =
        !retired &&
        viewer?.environmentId === environmentId &&
        viewer.conversationId &&
        isChatWindowViewing()
          ? viewer.conversationId
          : null
      if (!forceSend && activeCid === reportedViewedCid) return
      reportedViewedCid = activeCid
      session.sendFrame({
        type: 'report_view',
        conversationId: activeCid,
        viewing: Boolean(activeCid),
      })
      if (viewLeaseTimer !== undefined) {
        window.clearInterval(viewLeaseTimer)
        viewLeaseTimer = undefined
      }
      if (activeCid) {
        viewLeaseTimer = window.setInterval(() => {
          if (retired || reportedViewedCid !== activeCid || !isChatWindowViewing()) {
            syncRemoteViewLease()
            return
          }
          session.sendFrame({
            type: 'report_view',
            conversationId: activeCid,
            viewing: true,
          })
        }, 45_000)
      }
    }

    function markViewed() {
      syncRemoteViewLease()
      if (marking || viewer?.environmentId !== environmentId || !viewer.conversationId || !isChatWindowViewing()) return
      const ids = feed?.items.filter(n => !n.read && n.conversationId === viewer?.conversationId).map(n => n.id)
      if (!ids?.length) return
      marking = true
      // Retry on the next snapshot or focus. Don't optimistically clear a badge.
      void mark(ids).catch(() => {}).finally(() => { marking = false })
    }

    async function refresh() {
      if (retired) return
      if (syncing) { again = true; return }
      syncing = true
      try {
        const next = await invokeOnEnvironment<HostFeed>(environmentId, 'device_notifications')
        if (retired || !Array.isArray(next?.items)) return
        const previous = feed
        feed = next
        openRequested()
        push.update(next.notificationsEnabled, viewer?.zh ?? false)
        if (isRemoteWebSession() && (!previous || previous.unread !== next.unread)) {
          // A new push can arrive before the snapshot. Only withdraw known
          // read receipts and interaction requests that have been resolved.
          const settled = new Set(next.items.filter(n => n.read).map(n => n.id))
          for (const n of previous?.items ?? []) {
            if ((n.kind === 'approval' || n.kind === 'question') && !next.items.some(item => item.id === n.id)) settled.add(n.id)
          }
          if (settled.size) void closeBrowserNotices(environmentId, settled).catch(() => {})
        }
        for (const [id, close] of alerts) {
          if (!next.items.some(n => n.id === id && !n.read)) close()
        }
        if (!previous || previous.unread !== next.unread || JSON.stringify(previous.items) !== JSON.stringify(next.items)) publish()
        markViewed()
        // Initial loads (including session replacements) are history. Don't
        // replay old alerts or duplicate the embedded host's own native alerts.
        const cutoff = latest
        latest = next.items.reduce((time, item) => Math.max(time, item.createdAt), latest)
        if (!previous || !session || !next.notificationsEnabled) return
        const seen = new Set(previous.items.map(n => n.id))
        const notified = new Set<string>()
        for (const n of next.items) {
          if (n.read || n.createdAt < cutoff || seen.has(n.id) || notified.has(n.conversationId)) continue
          notified.add(n.conversationId)
          void alertUser(n).catch(() => {}) // OS notifications are optional.
        }
      } catch { /* A failed fetch cannot prove that a remote inbox is empty. */ }
      finally {
        syncing = false
        if (again) { again = false; void refresh() }
      }
    }

    let stop: (() => void) | undefined
    if (session) {
      stop = session.subscribeFrames(frame => {
        if (frame.type === 'tauri_event' && frame.event === changed) void refresh()
      })
      session.sendFrame({ type: 'listen', event: changed })
    } else {
      // The embedded host must stay subscribed even while editing remote items.
      void listen(changed, () => void refresh()).then(unlisten => {
        if (retired) unlisten()
        else stop = unlisten
      }).catch(() => {})
    }
    void refresh()
    syncRemoteViewLease()
    return {
      feed: () => feed, session, refresh, mark, markViewed, syncRemoteViewLease,
      dispose() {
        retired = true
        if (viewLeaseTimer !== undefined) window.clearInterval(viewLeaseTimer)
        if (reportedViewedCid && session && typeof session.sendFrame === 'function') {
          reportedViewedCid = null
          session.sendFrame({ type: 'report_view', conversationId: null, viewing: false })
        }
        push.dispose()
        stop?.()
        session?.sendFrame?.({ type: 'unlisten', event: changed })
        for (const close of alerts.values()) close()
      },
    }
  }

  function syncAllViewLeases() {
    for (const observer of observers.values()) {
      observer.syncRemoteViewLease()
      observer.markViewed()
    }
  }

  function clearAllViewLeases() {
    for (const observer of observers.values()) observer.syncRemoteViewLease()
  }

  function refresh() {
    syncAllViewLeases()
    for (const observer of observers.values()) void observer.refresh()
  }

  function start(registry: EnvironmentRegistry) {
    let lastCatalog = ''
    function reconcile() {
      const { entries, states } = registry.getSnapshot()
      if (isRemoteWebSession() && navigator.serviceWorker) {
        const enabled = entries.filter(e => e.enabled && states[e.target.environmentId]?.phase !== 'blocked')
          .map(e => e.target.environmentId)
        const key = JSON.stringify(enabled)
        if (key !== lastCatalog) {
          lastCatalog = key
          if (opening && !enabled.includes(opening.environmentId)) opening = undefined
          void pruneBrowserPush(new Set(enabled)).catch(() => {})
        }
      }
      const remaining = new Set(observers.keys())
      for (const entry of entries) {
        const id = entry.target.environmentId
        if (!entry.enabled || states[id]?.phase !== 'connected') continue
        const local = registry.isEmbeddedPrimaryLocal(id)
        const session = local ? null : registry.getSupervisor(id)?.getSession() ?? null
        if (!session && !local) continue
        remaining.delete(id)
        const prior = observers.get(id)
        if (prior?.session === session) continue
        prior?.dispose()
        observers.set(
          id,
          observe(id, session, () => {
            const currentEntries = registry.getSnapshot().entries
            const currentEntry = currentEntries.find(e => e.target.environmentId === id) ?? entry
            return deviceLabels(currentEntries)(currentEntry)
          }),
        )
      }
      for (const id of remaining) {
        observers.get(id)?.dispose()
        observers.delete(id)
      }
      if (remaining.size || [...snapshot.feeds.keys()].some(id => !observers.get(id)?.feed())) publish()
    }
    let disposed = false
    let stopOpen: (() => void) | undefined
    let stopHostPending: (() => void) | undefined
    const notifiedPendingDevices = new Set<string>()
    const handleHostPendingSnapshot = (snap: KivioLinkHostSnapshot) => {
      if (disposed) return
      const activeKeys = new Set<string>()
      if (snap.config.requireConnectDeviceApproval) {
        const docLang = typeof document !== 'undefined' ? document.documentElement?.lang : ''
        const zh = viewer?.zh ?? (docLang ? docLang.toLowerCase().startsWith('zh') : true)
        for (const dev of snap.pendingDevices) {
          const key = dev.proofKeyThumbprint || dev.verificationCode
          if (!key) continue
          activeKeys.add(key)
          if (notifiedPendingDevices.has(key)) continue
          notifiedPendingDevices.add(key)
          const noticeId = 'kivio-link-pending-device:' + key
          const label = dev.label || (zh ? '新设备' : 'New device')
          publishNotice({
            id: noticeId,
            tone: 'warning',
            message: zh
              ? `新设备「${label}」请求连接本机 · 验证码 ${dev.verificationCode}`
              : `New device "${label}" requested access · Code ${dev.verificationCode}`,
            actionLabel: zh ? '前往批准' : 'Review & approve',
            onAction: () => {
              dismissNotice(noticeId)
              window.location.hash = '#chat/settings?tab=remote'
            },
          })
        }
      }
      for (const key of notifiedPendingDevices) {
        if (!activeKeys.has(key)) {
          dismissNotice('kivio-link-pending-device:' + key)
          notifiedPendingDevices.delete(key)
        }
      }
    }
    if (safeIsTauriRuntime()) {
      let receivedHostEvent = false
      void hostKivioLinkApi
        .subscribeChanged((snap) => {
          receivedHostEvent = true
          handleHostPendingSnapshot(snap)
        })
        .then(stop => {
          if (disposed) stop()
          else stopHostPending = stop
        })
        .catch(() => {})
      void hostKivioLinkApi
        .snapshot()
        .then((snap) => {
          if (!disposed && !receivedHostEvent) handleHostPendingSnapshot(snap)
        })
        .catch(() => {})
    }
    const primary = registry.getSnapshot().primaryLocalEnvironmentId
    // The native notification receiver belongs to this window even when
    // its primary host is a separately running daemon.
    if (primary) {
      void listen<NoticeTarget>('device-notification-open', ({ payload }) => {
        if (disposed || !payload) return
        const { environmentId, conversationId, id } = payload
        const notices = observers.get(environmentId)?.feed()?.items
        if (notices?.some(n => n.id === id && n.conversationId === conversationId)) {
          viewer?.navigate({ kind: 'conversation', environmentId, id: conversationId })
        }
      }).then(stop => {
        if (disposed) stop()
        else stopOpen = stop
      }).catch(() => {})
    }
    const unsubscribe = registry.subscribe(reconcile)
    const stopPush = observeBrowserPush(refresh, (address, open) => {
      if (open) opening = address
      void observers.get(address.environmentId)?.refresh()
    })
    reconcile()
    // Recover missed events after sleep and when attached to an older host.
    const timer = window.setInterval(refresh, 60_000)
    window.addEventListener('focus', refresh)
    window.addEventListener('blur', clearAllViewLeases)
    document.addEventListener('visibilitychange', refresh)
    return () => {
      disposed = true
      stopOpen?.()
      stopHostPending?.()
      for (const key of notifiedPendingDevices) {
        dismissNotice('kivio-link-pending-device:' + key)
      }
      notifiedPendingDevices.clear()
      stopPush?.()
      unsubscribe()
      window.clearInterval(timer)
      window.removeEventListener('focus', refresh)
      window.removeEventListener('blur', clearAllViewLeases)
      document.removeEventListener('visibilitychange', refresh)
      for (const observer of observers.values()) observer.dispose()
      observers.clear()
      publish()
    }
  }

  return {
    start,
    refresh,
    mark(environmentId: string, ids: string[]) {
      return observers.get(environmentId)?.mark(ids) ?? Promise.reject(new Error('Device unavailable'))
    },
    view(next: Viewer) {
      const prevEnvId = viewer?.environmentId
      viewer = next
      openRequested()
      if (prevEnvId && prevEnvId !== next.environmentId) {
        observers.get(prevEnvId)?.syncRemoteViewLease()
      }
      observers.get(next.environmentId)?.markViewed()
      return () => {
        if (viewer === next) {
          viewer = undefined
          observers.get(next.environmentId)?.syncRemoteViewLease()
        }
      }
    },
    subscribe(listener: () => void) {
      listeners.add(listener)
      return () => { listeners.delete(listener) }
    },
    snapshot: () => snapshot,
  }
}

export const DeviceInboxContext = createContext<ReturnType<typeof createDeviceInbox> | null>(null)

export function useDeviceInbox(enabled: boolean) {
  const [inbox] = useState(createDeviceInbox)
  useEffect(() => {
    if (enabled) return inbox.start(getSharedEnvironmentRegistry())
  }, [inbox, enabled])
  return inbox
}

const noChange = () => () => {}
export function useDeviceNotices() {
  const inbox = useContext(DeviceInboxContext)
  const snapshot = useSyncExternalStore(inbox?.subscribe ?? noChange, inbox?.snapshot ?? (() => empty))
  return { inbox, ...snapshot }
}
