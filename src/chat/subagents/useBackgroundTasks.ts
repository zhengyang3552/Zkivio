import { useCallback, useSyncExternalStore } from 'react'
import { environmentReadScope, subscribeReadScope } from '../../api/environmentView'
import { api, type BackgroundTaskInfo } from '../../api/tauri'

const POLL_MS = 2500
const EMPTY: BackgroundTaskInfo[] = []
const scopedKey = (id: string, scope = environmentReadScope()) => `${scope}:${id}`
type Entry = {
  tasks: BackgroundTaskInfo[]
  listeners: Set<() => void>
  pending: boolean
  version: number
  timer?: ReturnType<typeof setTimeout>
  dispose: () => void
}
const entries = new Map<string, Entry>()
const pendingStops = new Map<string, Promise<void>>()

function notify(entry: Entry) {
  for (const listener of entry.listeners) listener()
}

function stopTimer(entry: Entry) {
  clearTimeout(entry.timer)
  entry.timer = undefined
}

async function refresh(key: string, id: string, scope: number, entry: Entry) {
  stopTimer(entry)
  if (entry.pending || document.hidden || entry.listeners.size === 0 || environmentReadScope() !== scope) return
  entry.pending = true
  const version = entry.version
  try {
    const tasks = await api.chatListBackgroundTasks(id)
    if (environmentReadScope() === scope && entries.get(key) === entry && entry.version === version) {
      // An unchanged empty list does not need to rerender either consumer.
      if (tasks.length || entry.tasks.length) {
        entry.tasks = tasks
        notify(entry)
      }
    }
  } catch {
    // Preserve the last known state on a transient IPC failure.
  } finally {
    entry.pending = false
    if (environmentReadScope() === scope && entries.get(key) === entry && entry.listeners.size && !document.hidden) {
      entry.timer = setTimeout(() => void refresh(key, id, scope, entry), POLL_MS)
    }
  }
}

function subscribe(key: string, id: string, scope: number, listener: () => void): () => void {
  let entry = entries.get(key)
  if (!entry) {
    const created: Entry = {
      tasks: EMPTY, listeners: new Set(), pending: false, version: 0, dispose: () => {},
    }
    const visibilityChanged = () => {
      if (document.hidden) stopTimer(created)
      else void refresh(key, id, scope, created)
    }
    document.addEventListener('visibilitychange', visibilityChanged)
    created.dispose = () => {
      stopTimer(created)
      document.removeEventListener('visibilitychange', visibilityChanged)
    }
    entries.set(key, created)
    entry = created
  }
  entry.listeners.add(listener)
  if (!entry.pending && !entry.timer) void refresh(key, id, scope, entry)
  const subscribed = entry
  return () => {
    subscribed.listeners.delete(listener)
    // Let StrictMode's synchronous cleanup/remount reuse the in-flight request.
    queueMicrotask(() => {
      if (!subscribed.listeners.size && entries.get(key) === subscribed) {
        subscribed.dispose()
        entries.delete(key)
      }
    })
  }
}

/** One polling lifecycle per visible conversation, shared by the header and dock. */
export function useBackgroundTasks(conversationId: string | null, active = true) {
  const scope = useSyncExternalStore(subscribeReadScope, environmentReadScope, environmentReadScope)
  const id = active ? conversationId : null
  const key = id ? scopedKey(id, scope) : null
  const listen = useCallback(
    (listener: () => void) => (key && id ? subscribe(key, id, scope, listener) : () => {}),
    [id, key, scope],
  )
  const snapshot = useCallback(() => (key ? entries.get(key)?.tasks ?? EMPTY : EMPTY), [key])
  return useSyncExternalStore(listen, snapshot, () => EMPTY)
}

/** Apply a confirmed stop/clear to every consumer; older reads cannot undo it. */
export function updateBackgroundTasks(id: string, update: (tasks: BackgroundTaskInfo[]) => BackgroundTaskInfo[]) {
  const entry = entries.get(scopedKey(id))
  if (!entry) return
  entry.version += 1
  entry.tasks = update(entry.tasks)
  notify(entry)
}

export function stopBackgroundTask(conversationId: string, task: BackgroundTaskInfo): Promise<void> {
  const scope = environmentReadScope()
  const key = JSON.stringify([scope, conversationId, task.source, task.id])
  const pending = pendingStops.get(key)
  if (pending) return pending
  const request = Promise.resolve().then(async () => {
    if (task.source === 'builtin') await api.chatKillBackgroundCommand(task.id)
    else await api.chatStopExternalBackgroundTask(task.conversationId ?? conversationId, task.id)
    if (environmentReadScope() === scope) {
      updateBackgroundTasks(conversationId, tasks => tasks.map(item => item.id === task.id && item.source === task.source
        ? { ...item, status: 'stopped' } : item))
    }
  }).finally(() => { pendingStops.delete(key) })
  pendingStops.set(key, request)
  return request
}
