import { environmentView, type EnvironmentView } from '../api/environmentView'
import type { Conversation } from './types'
import { draftKey } from './composerDraft'

// One entry per message. The RPC command ID is the UUID in the user message ID.
// Retain no message text, file paths or credentials in browser storage.
const prefix = 'kivio:pending-chat:1:'
const pending = new Set<string>()
const inFlight = new Map<string, string>()
const listeners = new Set<() => void>()
const publish = () => { for (const fn of listeners) fn() }
export function subscribePendingSends(fn: () => void) {
  listeners.add(fn)
  const storage = (event: StorageEvent) => {
    if (event.key?.startsWith(prefix)) {
      if (event.newValue == null) pending.delete(event.key)
      fn()
    }
  }
  window.addEventListener('storage', storage)
  return () => {
    listeners.delete(fn)
    window.removeEventListener('storage', storage)
  }
}

function scope(view: EnvironmentView, conversationId: string) {
  return prefix + JSON.stringify([view.environmentId, conversationId]) + ':'
}

export function pendingSend(view: EnvironmentView, conversationId: string) {
  const start = scope(view, conversationId)
  const match = (key: string | null) => key?.startsWith(start) && !inFlight.has(key)
    && /^msg_[0-9a-f-]{36}$/i.test(key.slice(start.length)) ? key.slice(start.length) : null
  for (const key of pending) {
    const id = match(key)
    if (id) return id
  }
  try {
    for (let i = 0; i < localStorage.length; i++) {
      const id = match(localStorage.key(i))
      if (id) return id
    }
  } catch { /* Memory-only fallback for restricted browsers. */ }
  return null
}

export function forgetPendingSend(view: EnvironmentView, conversationId: string, messageId: string) {
  const key = scope(view, conversationId) + messageId
  pending.delete(key)
  inFlight.delete(key)
  try { localStorage.removeItem(key) } catch { /* best effort */ }
  publish()
}

export function trackSend(view: EnvironmentView, conversationId: string, messageId: string) {
  const key = scope(view, conversationId) + messageId
  inFlight.set(key, draftKey(conversationId, view))
  try { localStorage.setItem(key, '1') } catch { /* Keep the in-memory receipt. */ }
  return (unknown: boolean) => {
    if (!unknown) return forgetPendingSend(view, conversationId, messageId)
    inFlight.delete(key)
    pending.add(key)
    publish()
  }
}

export function hasTrackedSend(key: string) {
  return [...inFlight.values()].includes(key)
}

type ReadWindow = (conversationId: string, anchor: string) => Promise<Conversation>
export async function verifySend(view: EnvironmentView, conversationId: string, messageId: string, read: ReadWindow) {
  if (environmentView() !== view) return null
  let result: Conversation
  try { result = await read(conversationId, messageId) } catch { return null }
  if (!result || environmentView() !== view || result.id !== conversationId
    || (result.environmentId && result.environmentId !== view.environmentId)
    || !result.messages?.some(m => m.id === messageId && m.role === 'user' && !m.optimistic)) return null
  return result
}
