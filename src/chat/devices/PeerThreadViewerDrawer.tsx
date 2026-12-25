import { DeviceGlyph } from '../../components/DeviceGlyph'
import { useCallback, useEffect, useRef, useState } from 'react'
import { ExternalLink, History, Loader2, RefreshCw, X } from 'lucide-react'
import {
  normalizePeerRelayMessage,
  normalizePeerRelaySnapshot,
  peerLinksApi,
  peerThreadRelayApi,
  type PeerRelayThreadMessage,
  type PeerThreadStreamEventPayload,
} from '../../api/peerHandoffContracts'
import { ErrorNotice } from '../../components/AppNotice'
import { notifyError } from '../../components/appNoticeStore'
import { Button, IconButton } from '../../components/Button'
import { pushEscapeHandler } from '../../components/escapeStack'
import type { Lang } from '../../components/i18n'
import {
  getSharedEnvironmentRegistry,
  useEnvironmentRuntimeSnapshot,
} from '../../environment-runtime/public/index'
import {
  closePeerThreadViewer,
  isPeerThreadDeletedError,
  removePeerThreadSnapshot,
  savePeerThreadSnapshot,
  usePeerThreadCachedSnapshot,
  usePeerThreadViewerTarget,
} from './peerThreadViewerStore'

/** 75s client silent-stream watchdog (server emits 15s keepalives + 60s upstream watchdog). */
const CLIENT_STREAM_WATCHDOG_MS = 75_000

interface LiveStreamEntry {
  readonly seq: number
  readonly eventType: string
  readonly summary: string
  readonly itemId: string | null
}

function summarizeStreamPayload(
  payload: PeerThreadStreamEventPayload,
  fallbackSeq: number,
): LiveStreamEntry | null {
  const item = payload.item
  if (item.kind === 'heartbeat' || item.kind === 'snapshot') return null
  if (item.kind === 'closed') {
    return {
      seq: fallbackSeq,
      eventType: 'closed',
      summary: item.reason || 'Stream closed',
      itemId: null,
    }
  }
  if (item.kind === 'delta') {
    return {
      seq: item.seq ?? fallbackSeq,
      eventType: item.channel ? `delta.${item.channel}` : 'delta',
      summary: item.delta,
      itemId: item.messageId ?? null,
    }
  }
  if (item.kind === 'tool_update') {
    const toolObj =
      typeof item.tool === 'object' && item.tool !== null
        ? (item.tool as Record<string, unknown>)
        : null
    const toolId =
      typeof toolObj?.id === 'string'
        ? toolObj.id
        : typeof toolObj?.toolCallId === 'string'
          ? toolObj.toolCallId
          : item.messageId ?? null
    const toolName =
      typeof toolObj?.name === 'string'
        ? toolObj.name
        : typeof toolObj?.toolName === 'string'
          ? toolObj.toolName
          : 'tool'
    const toolStatus =
      typeof toolObj?.status === 'string' ? ` · ${toolObj.status}` : ''
    return {
      seq: item.seq ?? fallbackSeq,
      eventType: 'tool_update',
      summary: `${toolName}${toolStatus}`,
      itemId: toolId,
    }
  }
  if (item.kind === 'status_changed') {
    return {
      seq: item.seq ?? fallbackSeq,
      eventType: 'status_changed',
      summary: item.response
        ? `${item.status}: ${item.response}`
        : item.error
          ? `${item.status}: ${item.error}`
          : item.status,
      itemId: null,
    }
  }
  if (item.kind === 'protocol_event') {
    return {
      seq: item.seq ?? fallbackSeq,
      eventType: 'protocol_event',
      summary:
        typeof item.event === 'string' ? item.event : JSON.stringify(item.event ?? {}),
      itemId: null,
    }
  }
  const seq = item.sequence ?? fallbackSeq
  const eventType = item.eventType ?? 'event'
  const summary =
    item.delta?.chunk ??
    item.message?.content ??
    item.error ??
    (item.status ? `${eventType}: ${item.status}` : eventType)
  const itemId = item.message?.toolCallId ?? item.message?.id ?? item.delta?.messageId ?? null
  return { seq, eventType, summary, itemId }
}

export function PeerThreadViewerDrawer({
  lang,
  onConnectedToInteract,
}: {
  lang: Lang
  onConnectedToInteract?: (environmentId: string, threadId: string) => void
}) {
  const zh = lang === 'zh'
  const target = usePeerThreadViewerTarget()
  const cachedSnapshot = usePeerThreadCachedSnapshot()
  const runtimeSnapshot = useEnvironmentRuntimeSnapshot()

  const targetKey = target ? `${target.environmentId}\0${target.threadId}` : null
  const activeTargetKeyRef = useRef<string | null>(targetKey)
  activeTargetKeyRef.current = targetKey

  const [messages, setMessages] = useState<PeerRelayThreadMessage[]>([])
  const messagesRef = useRef<PeerRelayThreadMessage[]>([])
  const [hasMoreHistory, setHasMoreHistory] = useState(false)
  const [nextCursor, setNextCursor] = useState<string | null>(null)
  const [loadingHistory, setLoadingHistory] = useState(false)
  const [remoteTitle, setRemoteTitle] = useState<string | null>(null)
  const [liveStateKey, setLiveStateKey] = useState<string | null>(null)
  const remoteTitleRef = useRef<string | null>(null)

  const updateMessages = useCallback((next: PeerRelayThreadMessage[]) => {
    messagesRef.current = next
    setMessages(next)
  }, [])

  const updateRemoteTitle = useCallback((next: string | null) => {
    remoteTitleRef.current = next
    setRemoteTitle(next)
  }, [])

  const [liveEntries, setLiveEntries] = useState<LiveStreamEntry[]>([])
  const [streamPhase, setStreamPhase] = useState<'connecting' | 'live' | 'stale' | 'error'>(
    'connecting',
  )
  const [errorMessage, setErrorMessage] = useState<string | null>(null)
  const [expandedItems, setExpandedItems] = useState<Record<string, string>>({})
  const [connectingDirect, setConnectingDirect] = useState(false)
  const [reconnectState, setReconnectState] = useState<{ key: string | null; nonce: number }>({
    key: null,
    nonce: 0,
  })
  const reconnectNonce = reconnectState.key === targetKey ? reconnectState.nonce : 0
  const bumpReconnect = useCallback(() => {
    setReconnectState((prev) => ({
      key: activeTargetKeyRef.current,
      nonce: prev.key === activeTargetKeyRef.current ? prev.nonce + 1 : 1,
    }))
  }, [])
  /** Monotonic revision of the active target's message stream to prevent stale initial history from overwriting newer subscribe/live updates. */
  const messageStreamVersionRef = useRef(0)

  useEffect(() => {
    if (!target) return
    return pushEscapeHandler(() => {
      closePeerThreadViewer()
      return true
    })
  }, [target])

  const loadHistoryPage = useCallback(
    async (cursor?: string | null) => {
      if (!target) return
      const reqEnv = target.environmentId
      const reqThread = target.threadId
      const reqKey = `${reqEnv}\0${reqThread}`
      const startedVersion = messageStreamVersionRef.current
      setLoadingHistory(true)
      try {
        const page = await peerThreadRelayApi.history({
          environmentId: reqEnv,
          threadId: reqThread,
          cursor,
          limit: 20,
        })
        if (activeTargetKeyRef.current !== reqKey) return
        if (!cursor && messageStreamVersionRef.current !== startedVersion) {
          // A newer subscribe snapshot or live message already advanced this thread; do not overwrite it with older history.
          return
        }
        messageStreamVersionRef.current += 1
        setLiveStateKey(reqKey)
        const nextMessages = cursor
          ? (() => {
              const existingIds = new Set(messagesRef.current.map((m) => m.id))
              const olderUnique = page.messages.filter((m) => !existingIds.has(m.id))
              return [...olderUnique, ...messagesRef.current]
            })()
          : [...page.messages]
        updateMessages(nextMessages)
        setHasMoreHistory(page.hasMore)
        setNextCursor(page.nextCursor)
        void savePeerThreadSnapshot({
          environmentId: reqEnv,
          threadId: reqThread,
          title: remoteTitleRef.current ?? target.title ?? null,
          messages: nextMessages,
          hasMoreHistory: page.hasMore,
          nextCursor: page.nextCursor,
        })
      } catch (error) {
        if (activeTargetKeyRef.current !== reqKey) return
        if (isPeerThreadDeletedError(error)) {
          messageStreamVersionRef.current += 1
          void removePeerThreadSnapshot(reqEnv, reqThread)
          updateMessages([])
          setHasMoreHistory(false)
          setNextCursor(null)
          setLiveStateKey(reqKey)
        }
        setErrorMessage(error instanceof Error ? error.message : String(error))
      } finally {
        if (activeTargetKeyRef.current === reqKey) {
          setLoadingHistory(false)
        }
      }
    },
    [target, updateMessages],
  )

  useEffect(() => {
    if (!target) {
      messageStreamVersionRef.current += 1
      setReconnectState((prev) => (prev.key === null && prev.nonce === 0 ? prev : { key: null, nonce: 0 }))
      updateMessages([])
      setLiveEntries([])
      setExpandedItems({})
      setErrorMessage(null)
      updateRemoteTitle(null)
      setLiveStateKey(null)
      return
    }

    const reqKey = `${target.environmentId}\0${target.threadId}`
    let cancelled = false
    let activeSubscriptionId: string | null = null
    let unlistenStream: (() => void) | null = null
    let watchdogTimer: ReturnType<typeof setTimeout> | null = null
    let localSeq = 0

    const cleanupStreamListener = () => {
      const fn = unlistenStream
      unlistenStream = null
      try {
        fn?.()
      } catch {
        // Ignore teardown errors if underlying transport already closed.
      }
    }

    const discardDeletedThread = () => {
      messageStreamVersionRef.current += 1
      void removePeerThreadSnapshot(target.environmentId, target.threadId)
      updateMessages([])
      setHasMoreHistory(false)
      setNextCursor(null)
      setLiveStateKey(reqKey)
    }

    const armWatchdog = () => {
      if (watchdogTimer !== null) clearTimeout(watchdogTimer)
      watchdogTimer = setTimeout(() => {
        if (cancelled) return
        setStreamPhase('stale')
        bumpReconnect()
      }, CLIENT_STREAM_WATCHDOG_MS)
    }

    setStreamPhase('connecting')
    setErrorMessage(null)
    if (reconnectNonce === 0) {
      messageStreamVersionRef.current += 1
      setReconnectState((prev) => (prev.key === null && prev.nonce === 0 ? prev : { key: null, nonce: 0 }))
      updateMessages([])
      setHasMoreHistory(false)
      setNextCursor(null)
      updateRemoteTitle(null)
      setLiveEntries([])
      setExpandedItems({})
      setLiveStateKey(null)
      void loadHistoryPage()
    }

    void (async () => {
      try {
        const unlisten = await peerThreadRelayApi.onStreamEvent((event) => {
          if (cancelled) return
          if (activeSubscriptionId && event.subscriptionId !== activeSubscriptionId) {
            return
          }
          if (
            event.environmentId !== target.environmentId ||
            event.threadId !== target.threadId
          ) {
            return
          }
          localSeq += 1
          setStreamPhase('live')
          armWatchdog()
          if (event.item.kind === 'snapshot') {
            const snap = normalizePeerRelaySnapshot(event.item.snapshot)
            const nextTitle = snap.title || null
            updateRemoteTitle(nextTitle)
            const persistedMessages =
              snap.messages.length > 0 ? snap.messages : messagesRef.current
            if (snap.messages.length > 0) {
              messageStreamVersionRef.current += 1
              updateMessages(snap.messages)
              setLiveStateKey(reqKey)
            }
            const nextHasMore =
              snap.hasMoreHistory !== undefined || snap.nextHistoryCursor !== null
                ? Boolean(snap.hasMoreHistory)
                : undefined
            const nextHistoryCursor =
              snap.hasMoreHistory !== undefined || snap.nextHistoryCursor !== null
                ? (snap.nextHistoryCursor ?? null)
                : undefined
            if (nextHasMore !== undefined) {
              setHasMoreHistory(nextHasMore)
              setNextCursor(nextHistoryCursor ?? null)
            }
            if (snap.messages.length > 0 || (nextTitle && persistedMessages.length > 0)) {
              void savePeerThreadSnapshot({
                environmentId: target.environmentId,
                threadId: target.threadId,
                title: nextTitle,
                messages: persistedMessages,
                ...(nextHasMore !== undefined ? { hasMoreHistory: nextHasMore } : {}),
                ...(nextHistoryCursor !== undefined ? { nextCursor: nextHistoryCursor } : {}),
              })
            }
            return
          }
          if (event.item.kind === 'event' && event.item.message) {
            const msg = normalizePeerRelayMessage(event.item.message)
            messageStreamVersionRef.current += 1
            setLiveStateKey(reqKey)
            const prev = messagesRef.current
            const nextMessages = prev.some((m) => m.id === msg.id)
              ? prev.map((m) => (m.id === msg.id ? msg : m))
              : [...prev, msg]
            updateMessages(nextMessages)
            void savePeerThreadSnapshot({
              environmentId: target.environmentId,
              threadId: target.threadId,
              title: remoteTitleRef.current ?? target.title ?? null,
              messages: nextMessages,
            })
          }
          if (event.item.kind === 'event' && event.item.error) {
            if (isPeerThreadDeletedError(event.item.error)) discardDeletedThread()
            setStreamPhase('error')
            setErrorMessage(event.item.error)
            return
          }
          if (event.item.kind === 'status_changed' && event.item.error) {
            if (isPeerThreadDeletedError(event.item.error)) discardDeletedThread()
            setStreamPhase('error')
            setErrorMessage(event.item.error)
          }
          if (event.item.kind === 'closed' && isPeerThreadDeletedError(event.item.reason)) {
            discardDeletedThread()
          }
          const entry = summarizeStreamPayload(event, localSeq)
          if (entry) {
            setLiveEntries((prev) => [...prev.slice(-199), entry])
          }
        })
        if (cancelled) {
          try {
            unlisten()
          } catch {
            // Ignore cleanup error after unmount.
          }
          return
        }
        unlistenStream = unlisten

        const sub = await peerThreadRelayApi.subscribe({
          environmentId: target.environmentId,
          threadId: target.threadId,
        })
        if (cancelled) {
          cleanupStreamListener()
          void peerThreadRelayApi.unsubscribe(sub.subscriptionId).catch(() => {})
          return
        }
        activeSubscriptionId = sub.subscriptionId
        const snapTitle = sub.snapshot?.title || null
        if (snapTitle) updateRemoteTitle(snapTitle)
        if (sub.snapshot?.messages?.length) {
          messageStreamVersionRef.current += 1
          setLiveStateKey(reqKey)
          updateMessages(sub.snapshot.messages)
          setHasMoreHistory(Boolean(sub.snapshot.hasMoreHistory))
          setNextCursor(sub.snapshot.nextHistoryCursor ?? null)
          void savePeerThreadSnapshot({
            environmentId: target.environmentId,
            threadId: target.threadId,
            title: snapTitle ?? target.title ?? null,
            messages: sub.snapshot.messages,
            hasMoreHistory: Boolean(sub.snapshot.hasMoreHistory),
            nextCursor: sub.snapshot.nextHistoryCursor ?? null,
          })
        }
        setStreamPhase('live')
        armWatchdog()
      } catch (error) {
        cleanupStreamListener()
        if (cancelled) return
        if (isPeerThreadDeletedError(error)) discardDeletedThread()
        setStreamPhase('error')
        setErrorMessage(error instanceof Error ? error.message : String(error))
      }
    })()

    return () => {
      cancelled = true
      if (watchdogTimer !== null) clearTimeout(watchdogTimer)
      cleanupStreamListener()
      if (activeSubscriptionId) {
        const subId = activeSubscriptionId
        activeSubscriptionId = null
        void peerThreadRelayApi.unsubscribe(subId).catch(() => {})
      }
    }
  }, [bumpReconnect, loadHistoryPage, reconnectNonce, target, updateMessages, updateRemoteTitle])

  const handleInspectItem = async (itemId: string) => {
    if (!target || expandedItems[itemId]) return
    try {
      const detail = await peerThreadRelayApi.item({
        environmentId: target.environmentId,
        threadId: target.threadId,
        itemId,
      })
      setExpandedItems((prev) => ({
        ...prev,
        [itemId]: JSON.stringify(detail.item, null, 2),
      }))
    } catch (error) {
      notifyError(error instanceof Error ? error.message : String(error))
    }
  }

  const handleConnectToInteract = async () => {
    if (!target || connectingDirect) return
    setConnectingDirect(true)
    setErrorMessage(null)
    try {
      const registry = getSharedEnvironmentRegistry()
      const existingEntry = runtimeSnapshot.entries.find(
        (entry) => entry.target.environmentId === target.environmentId,
      )
      const existingPhase = runtimeSnapshot.states[target.environmentId]?.phase
      if (!existingEntry || existingPhase === 'blocked') {
        const minted = await peerLinksApi.mintClientPairing({
          environmentId: target.environmentId,
        })
        if (minted.type === 'unsupported') {
          throw new Error(
            minted.message ||
              (zh ? '对端连接暂不支持签发客户端直连凭据' : `Direct pairing unsupported (${minted.reason})`),
          )
        }
        const primaryUrl = minted.urls[0]
        if (!primaryUrl) {
          throw new Error(
            zh ? '对端节点未返回可用连接地址' : 'Peer environment did not report a reachable URL',
          )
        }
        await registry.pairDirectEnvironment({
          httpBaseUrl: primaryUrl,
          pairingCode: minted.credential,
          expectedEnvironmentId: target.environmentId,
        })
      } else if (existingPhase !== 'connected') {
        registry.retryEnvironment(target.environmentId)
      }
      onConnectedToInteract?.(target.environmentId, target.threadId)
      closePeerThreadViewer()
    } catch (error) {
      notifyError(error instanceof Error ? error.message : String(error))
    } finally {
      setConnectingDirect(false)
    }
  }

  if (!target) return null

  const hasLiveData = targetKey !== null && liveStateKey === targetKey
  const activeCached =
    cachedSnapshot &&
    cachedSnapshot.environmentId === target.environmentId &&
    cachedSnapshot.threadId === target.threadId
      ? cachedSnapshot
      : null
  const displayedMessages = hasLiveData ? messages : (activeCached?.messages ?? messages)
  const displayedHasMoreHistory = hasLiveData ? hasMoreHistory : (activeCached?.hasMoreHistory ?? false)
  const displayedNextCursor = hasLiveData ? nextCursor : (activeCached?.nextCursor ?? null)
  const displayedTitle =
    target.title || (hasLiveData ? remoteTitle : (remoteTitle ?? activeCached?.title)) || target.threadId

  const knownEntry = runtimeSnapshot.entries.find(
    (entry) => entry.target.environmentId === target.environmentId,
  )
  const envLabel = knownEntry?.target.label || target.environmentId

  return (
    <div
      className="fixed inset-0 z-50 flex justify-end bg-[var(--backdrop,rgba(0,0,0,0.35))]"
      role="dialog"
      aria-modal="true"
      aria-label={zh ? '远端委派会话实时预览' : 'Peer-delegated thread live viewer'}
      data-testid="peer-thread-viewer-drawer"
      onClick={(event) => {
        if (event.target === event.currentTarget) closePeerThreadViewer()
      }}
    >
      <aside className="flex h-full w-full max-w-lg flex-col border-l border-[var(--border)] bg-[var(--bg)] shadow-xl">
        <header className="flex items-center justify-between gap-3 border-b border-[var(--theme-surface-border)] px-5 py-4">
          <span className="grid size-10 shrink-0 place-items-center rounded-xl bg-[var(--accent-soft)] text-[var(--accent)]">
            <DeviceGlyph kind={knownEntry?.target.kind ?? 'Direct'} />
          </span>
          <div className="min-w-0 flex-1">
            <div className="flex min-w-0 items-center gap-1.5 whitespace-nowrap text-xs text-[var(--text-muted)]">
              <span className="min-w-0 truncate">{envLabel}</span>
              <span className="shrink-0">·</span>
              <span className="inline-flex shrink-0 items-center gap-1 whitespace-nowrap">
                <i aria-hidden="true" className={`size-1.5 shrink-0 rounded-full ${streamPhase === 'live' ? 'bg-[var(--success)]' : 'bg-[var(--text-faint)]'}`} />
                {streamPhase === 'live'
                  ? zh
                    ? '只读实时流'
                    : 'Read-only live'
                  : streamPhase === 'connecting'
                    ? zh
                      ? '连接流中…'
                      : 'Connecting…'
                    : zh
                      ? '重连中'
                      : 'Reconnecting'}
              </span>
            </div>
            <h3 className="mt-0.5 truncate text-sm font-semibold text-[var(--text)]">
              {displayedTitle}
            </h3>
          </div>
          <div className="flex shrink-0 items-center gap-1.5">
            <Button
              size="sm"
              variant="primary"
              disabled={connectingDirect}
              data-testid="peer-thread-connect-interact-btn"
              onClick={() => void handleConnectToInteract()}
            >
              {connectingDirect ? (
                <Loader2 size={13} className="animate-spin" aria-hidden="true" />
              ) : (
                <ExternalLink size={13} aria-hidden="true" />
              )}
              <span>{zh ? '连接并交互' : 'Connect to interact'}</span>
            </Button>
            <IconButton
              size="sm"
              variant="ghost"
              label={zh ? '关闭预览' : 'Close viewer'}
              onClick={closePeerThreadViewer}
            >
              <X size={15} aria-hidden="true" />
            </IconButton>
          </div>
        </header>

        <div className="custom-scrollbar flex-1 space-y-3 overflow-y-auto p-4">
          {errorMessage && <ErrorNotice message={errorMessage} />}

          {displayedHasMoreHistory && (
            <div className="flex justify-center">
              <Button
                size="sm"
                variant="default"
                disabled={loadingHistory}
                onClick={() => void loadHistoryPage(displayedNextCursor)}
              >
                <History size={13} aria-hidden="true" />
                <span>{zh ? '加载更早历史' : 'Load older messages'}</span>
              </Button>
            </div>
          )}

          {displayedMessages.map((msg) => (
            <article
              key={msg.id}
              className="rounded-xl border border-[var(--border)] bg-[var(--theme-surface-soft)] p-3 text-xs"
            >
              <div className="mb-1 flex items-center justify-between text-[11px] text-[var(--text-muted)]">
                <span className="font-medium uppercase">{msg.role}</span>
                {msg.toolName && <span>{msg.toolName}</span>}
              </div>
              <p className="whitespace-pre-wrap break-words text-[var(--text)]">
                {msg.content || (zh ? '无文本摘要' : 'No text preview')}
              </p>
            </article>
          ))}

          {liveEntries.length > 0 && (
            <section className="space-y-1.5">
              <div className="flex items-center justify-between text-[11px] font-medium text-[var(--text-muted)]">
                <span>{zh ? '实时增量事件' : 'Live stream updates'}</span>
                <IconButton
                  size="xs"
                  variant="ghost"
                  label={zh ? '重新订阅' : 'Resubscribe'}
                  onClick={bumpReconnect}
                >
                  <RefreshCw size={12} aria-hidden="true" />
                </IconButton>
              </div>
              {liveEntries.map((entry) => (
                <div
                  key={`${entry.seq}-${entry.eventType}`}
                  className="rounded-lg border border-[var(--theme-surface-border)] bg-[var(--theme-surface-muted)] px-3 py-2 text-xs"
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-mono text-[10px] text-[var(--text-muted)]">
                      #{entry.seq} · {entry.eventType}
                    </span>
                    {entry.itemId && !expandedItems[entry.itemId] && (
                      <Button
                        size="sm"
                        variant="ghost"
                        onClick={() => void handleInspectItem(entry.itemId!)}
                      >
                        {zh ? '查看详情' : 'Inspect'}
                      </Button>
                    )}
                  </div>
                  <p className="mt-1 whitespace-pre-wrap break-words text-[var(--text)]">
                    {entry.summary}
                  </p>
                  {entry.itemId && expandedItems[entry.itemId] && (
                    <pre className="custom-scrollbar mt-2 max-h-40 overflow-auto rounded border border-[var(--border)] bg-[var(--bg)] p-2 font-mono text-[11px] text-[var(--text-muted)]">
                      {expandedItems[entry.itemId]}
                    </pre>
                  )}
                </div>
              ))}
            </section>
          )}

          {!loadingHistory && displayedMessages.length === 0 && liveEntries.length === 0 && !errorMessage && (
            <p className="py-8 text-center text-xs text-[var(--text-muted)]">
              {zh
                ? '正在等待远端节点推送会话输出…'
                : 'Waiting for output from peer environment…'}
            </p>
          )}
        </div>
      </aside>
    </div>
  )
}
