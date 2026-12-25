import { useCallback, useSyncExternalStore } from 'react'
import { environmentView } from '../../api/environmentView'
import { chatApi, type SideAskStreamEvent } from '../api'

export type DockSideAskRequest = {
  quote?: string
  sourceMessageId?: string
  nonce: number
} | null

export interface SideAskMessage {
  id: string
  role: 'user' | 'assistant'
  content: string
  quotedText?: string
  /** 划词来源主对话消息 ID，绑定在对应用户轮次上，避免后续追问或重试串用旧来源。 */
  sourceMessageId?: string
  reasoning?: string
  streaming?: boolean
  cancelled?: boolean
  truncated?: boolean
  error?: string
}

export interface SideAskSession {
  messages: SideAskMessage[]
  pendingQuote: string | null
  sourceMessageId: string | null
  includeContext: boolean
  draft: string
  activeRequestId: string | null
  cancellingRequestId: string | null
}

const MAX_SIDE_ASK_SESSIONS = 20

export function createEmptySideAskSession(): SideAskSession {
  return {
    messages: [],
    pendingQuote: null,
    sourceMessageId: null,
    includeContext: true,
    draft: '',
    activeRequestId: null,
    cancellingRequestId: null,
  }
}

const EMPTY_SIDE_ASK_SESSION: SideAskSession = Object.freeze({
  ...createEmptySideAskSession(),
  messages: Object.freeze([]) as unknown as SideAskMessage[],
})

interface RequestBinding {
  sessionKey: string
  assistantId: string
  cancelled: boolean
}

interface PendingDeltaBuffer {
  content: string
  reasoning: string
}

// 按主对话隔离的内存会话表：切换对话时保留各自的旁路追问记录与进行中的流式响应。
const sessions = new Map<string, SideAskSession>()
const requestToSession = new Map<string, RequestBinding>()
const pendingDeltas = new Map<string, PendingDeltaBuffer>()
const keySubscribers = new Map<string, Set<() => void>>()
let deltaFlushHandle: number | null = null

function pruneIdleSessions(preserveKey?: string) {
  if (sessions.size <= MAX_SIDE_ASK_SESSIONS) return
  for (const [key, session] of sessions) {
    if (sessions.size <= MAX_SIDE_ASK_SESSIONS) break
    if (key === preserveKey || session.activeRequestId !== null) continue
    sessions.delete(key)
  }
}

function emitKeyChange(key: string) {
  const listeners = keySubscribers.get(key)
  if (!listeners) return
  for (const listener of listeners) listener()
}

function emitAllChanges() {
  for (const listeners of keySubscribers.values()) {
    for (const listener of listeners) listener()
  }
}

function cancelScheduledDeltaFlush() {
  if (deltaFlushHandle !== null && typeof window !== 'undefined') {
    window.cancelAnimationFrame(deltaFlushHandle)
  }
  deltaFlushHandle = null
}

function flushRequestDelta(requestId: string) {
  const buffer = pendingDeltas.get(requestId)
  if (!buffer) return
  pendingDeltas.delete(requestId)
  if (!buffer.content && !buffer.reasoning) return
  const binding = requestToSession.get(requestId)
  if (!binding) return
  updateSideAskSession(binding.sessionKey, (prev) => ({
    ...prev,
    messages: prev.messages.map((msg) => {
      if (msg.id !== binding.assistantId) return msg
      return {
        ...msg,
        ...(buffer.content ? { content: msg.content + buffer.content } : {}),
        ...(buffer.reasoning ? { reasoning: (msg.reasoning ?? '') + buffer.reasoning } : {}),
      }
    }),
  }))
}

function flushAllPendingDeltas() {
  deltaFlushHandle = null
  if (pendingDeltas.size === 0) return
  const ids = [...pendingDeltas.keys()]
  for (const id of ids) {
    flushRequestDelta(id)
  }
}

function scheduleDeltaFlush() {
  if (deltaFlushHandle !== null) return
  if (typeof window !== 'undefined' && typeof window.requestAnimationFrame === 'function') {
    deltaFlushHandle = window.requestAnimationFrame(flushAllPendingDeltas)
  } else {
    queueMicrotask(flushAllPendingDeltas)
  }
}

export function sideAskSessionKeyFor(conversationId: string | null, draftScope = ''): string {
  const { environmentId } = environmentView()
  return JSON.stringify(conversationId?.trim()
    ? [environmentId, 'conversation', conversationId]
    : [environmentId, 'draft', draftScope])
}

export function getOrCreateSideAskSession(key: string): SideAskSession {
  let session = sessions.get(key)
  if (!session) {
    session = createEmptySideAskSession()
    sessions.set(key, session)
    pruneIdleSessions(key)
  }
  return session
}

export function clearSideAskSession(key: string) {
  const existing = sessions.get(key)
  if (!existing) return
  if (existing.activeRequestId) {
    const activeId = existing.activeRequestId
    pendingDeltas.delete(activeId)
    requestToSession.delete(activeId)
    void chatApi.cancelSideAsk(activeId)
  }
  sessions.delete(key)
  emitKeyChange(key)
}

/** 欢迎页首条发送创建出真实对话 ID 时，把草稿态旁路会话及活跃流平滑迁移到新对话下。 */
export function migrateSideAskSession(fromKey: string, toKey: string) {
  if (fromKey === toKey) return
  const source = sessions.get(fromKey)
  if (!source) return
  const hasContent = source.messages.length > 0 || Boolean(source.draft.trim()) || Boolean(source.pendingQuote)
  if (!hasContent) {
    sessions.delete(fromKey)
    return
  }
  const target = sessions.get(toKey)
  if (target && (target.messages.length > 0 || target.activeRequestId !== null)) return
  sessions.delete(fromKey)
  sessions.set(toKey, source)
  for (const binding of requestToSession.values()) {
    if (binding.sessionKey === fromKey) {
      binding.sessionKey = toKey
    }
  }
  emitKeyChange(fromKey)
  emitKeyChange(toKey)
}

export function updateSideAskSession(key: string, updater: (prev: SideAskSession) => SideAskSession) {
  const prev = getOrCreateSideAskSession(key)
  const next = updater(prev)
  if (next === prev) return
  sessions.set(key, next)
  emitKeyChange(key)
}

export function bindSideAskRequest(requestId: string, sessionKey: string, assistantId: string) {
  requestToSession.set(requestId, { sessionKey, assistantId, cancelled: false })
}

export function unbindSideAskRequest(requestId: string) {
  pendingDeltas.delete(requestId)
  requestToSession.delete(requestId)
}

export function hasBoundSideAskRequest(requestId: string): boolean {
  return requestToSession.has(requestId)
}

export function markSideAskRequestCancelling(requestId: string) {
  const binding = requestToSession.get(requestId)
  if (!binding) return
  binding.cancelled = true
  updateSideAskSession(binding.sessionKey, (prev) => (
    prev.activeRequestId === requestId && prev.cancellingRequestId !== requestId
      ? { ...prev, cancellingRequestId: requestId }
      : prev
  ))
}

export function isSideAskRequestCancelled(requestId: string): boolean {
  return requestToSession.get(requestId)?.cancelled ?? false
}

export function applySideAskStreamEvent(event: SideAskStreamEvent) {
  const binding = requestToSession.get(event.requestId)
  if (!binding) return

  if (event.kind === 'delta' || event.kind === 'reasoning') {
    const chunk = event.delta ?? ''
    if (!chunk) return
    let buffer = pendingDeltas.get(event.requestId)
    if (!buffer) {
      buffer = { content: '', reasoning: '' }
      pendingDeltas.set(event.requestId, buffer)
    }
    if (event.kind === 'delta') buffer.content += chunk
    else buffer.reasoning += chunk
    scheduleDeltaFlush()
    return
  }

  // 终态先同步刷出未落盘的缓冲增量，避免末段内容与终态错位。
  flushRequestDelta(event.requestId)
  const { sessionKey, assistantId } = binding
  updateSideAskSession(sessionKey, (prev) => {
    const messages = prev.messages.map((msg) => {
      if (msg.id !== assistantId) return msg
      const fullContent = event.full !== undefined && event.full.length >= msg.content.length
        ? event.full
        : msg.content
      const fullReasoning = event.reasoning !== undefined && event.reasoning.length >= (msg.reasoning?.length ?? 0)
        ? event.reasoning
        : msg.reasoning
      return {
        ...msg,
        content: fullContent,
        reasoning: fullReasoning || undefined,
        streaming: false,
        cancelled: event.reason === 'cancelled',
        truncated: event.reason === 'length',
        error: event.reason === 'error' ? (event.error || 'Request failed') : undefined,
      }
    })
    const activeRequestId = prev.activeRequestId === event.requestId ? null : prev.activeRequestId
    const cancellingRequestId = prev.cancellingRequestId === event.requestId ? null : prev.cancellingRequestId
    return { ...prev, messages, activeRequestId, cancellingRequestId }
  })
  requestToSession.delete(event.requestId)
}

let streamListenPromise: Promise<void> | null = null
let streamUnlisten: (() => void) | null = null
let streamListenGen = 0

export function disposeSideAskStreamListener() {
  streamListenGen += 1
  streamListenPromise = null
  const unlisten = streamUnlisten
  streamUnlisten = null
  try {
    unlisten?.()
  } catch {
    // Ignore teardown errors when the underlying event channel is already closed.
  }
}

export function ensureSideAskStreamListener(): Promise<void> {
  if (!streamListenPromise) {
    const gen = ++streamListenGen
    streamListenPromise = chatApi.onSideAskStream(applySideAskStreamEvent)
      .then((unlisten) => {
        if (gen !== streamListenGen) {
          try {
            unlisten()
          } catch {
            // Ignore late-resolved cleanup errors.
          }
          return
        }
        streamUnlisten = unlisten
      })
      .catch((err) => {
        console.error('[side-ask] failed to subscribe stream event:', err)
        if (gen === streamListenGen) {
          streamListenPromise = null
        }
      })
  }
  return streamListenPromise
}

export function resetSideAskSessionsForTest() {
  cancelScheduledDeltaFlush()
  disposeSideAskStreamListener()
  pendingDeltas.clear()
  sessions.clear()
  requestToSession.clear()
  emitAllChanges()
}

export function useSideAskSession(sessionKey: string): SideAskSession {
  const subscribe = useCallback((listener: () => void) => {
    let listeners = keySubscribers.get(sessionKey)
    if (!listeners) {
      listeners = new Set()
      keySubscribers.set(sessionKey, listeners)
    }
    listeners.add(listener)
    return () => {
      const current = keySubscribers.get(sessionKey)
      if (!current) return
      current.delete(listener)
      if (current.size === 0) keySubscribers.delete(sessionKey)
    }
  }, [sessionKey])

  const getSnapshot = useCallback(
    () => sessions.get(sessionKey) ?? EMPTY_SIDE_ASK_SESSION,
    [sessionKey],
  )

  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
}
