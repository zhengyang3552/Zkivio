import type { Automation } from '../../api/automationContracts'
import { withPinnedEnvironmentOwner } from '../../api/environmentIpc'
import {
  environmentScopeKey,
  environmentView,
  subscribeEnvironmentView,
  type EnvironmentView,
} from '../../api/environmentView'
import { isTauriRuntime } from '../../api/tauri'
import { createWindowStore } from '../../utils/windowStore'
import { createDraftViewPresence } from '../public/draftLifecycle'
import { automationApi } from './api'

export const AUTOMATION_SAVE_DEBOUNCE_MS = 400

export type AutomationSaveStatus = 'saved' | 'pending' | 'saving' | 'error' | 'conflict'

/** Open automation draft and its ordered save. Run/export state stays elsewhere. */
export interface AutomationDraftState {
  draft: Automation | null
  dirty: boolean
  status: AutomationSaveStatus
  error: string
  /** Non-empty when an external update collided with a dirty local draft. */
  remoteHint: string
  session: number
  /** Echo of our own successful write, so a remote event can be ignored. */
  lastSelfUpdatedAt: string
  /** Bumped after a successful write so a mounted page can refresh its list. */
  savedEpoch: number
}

const EMPTY: AutomationDraftState = {
  draft: null,
  dirty: false,
  status: 'saved',
  error: '',
  remoteHint: '',
  session: 0,
  lastSelfUpdatedAt: '',
  savedEpoch: 0,
}

interface AutomationDraftPartition {
  owner: EnvironmentView
  state: AutomationDraftState
  saveTimer: ReturnType<typeof setTimeout> | null
  retiredIds: Set<string>
}

export const automationDraftStore = createWindowStore<AutomationDraftState>(EMPTY)
const viewPresence = createDraftViewPresence()

export const automationDraftPresence = viewPresence
export const attachAutomationDraftView = viewPresence.attachView

const partitions = new Map<string, AutomationDraftPartition>()
let currentScopeKey = environmentScopeKey()

function clearPartitionTimer(partition: AutomationDraftPartition | undefined) {
  if (!partition || partition.saveTimer == null) return
  clearTimeout(partition.saveTimer)
  partition.saveTimer = null
}

function ensurePartition(scopeKey = environmentScopeKey(), owner = environmentView()): AutomationDraftPartition {
  let partition = partitions.get(scopeKey)
  if (!partition) {
    partition = {
      owner,
      state: { ...EMPTY },
      saveTimer: null,
      retiredIds: new Set<string>(),
    }
    partitions.set(scopeKey, partition)
  } else if (environmentScopeKey(owner) === scopeKey) {
    partition.owner = owner
  }
  return partition
}

function updatePartitionState(
  scopeKey: string,
  recipe: (prev: AutomationDraftState) => AutomationDraftState,
): AutomationDraftState {
  const partition = ensurePartition(scopeKey)
  const next = recipe(partition.state)
  partition.state = next
  if (scopeKey === environmentScopeKey()) {
    automationDraftStore.setState(() => next)
  }
  return next
}

subscribeEnvironmentView(() => {
  const nextKey = environmentScopeKey()
  if (nextKey !== currentScopeKey) {
    const departingKey = currentScopeKey
    const departing = partitions.get(departingKey)
    currentScopeKey = nextKey
    if (departing?.saveTimer != null) {
      clearPartitionTimer(departing)
      void flushAutomationDraftForScope(departingKey).catch(() => {})
    }
  }
  const active = ensurePartition(nextKey, environmentView())
  automationDraftStore.setState(() => active.state)
})

export function resetAutomationDraftStore() {
  for (const partition of partitions.values()) {
    clearPartitionTimer(partition)
    partition.retiredIds.clear()
  }
  partitions.clear()
  currentScopeKey = environmentScopeKey()
  viewPresence.reset()
  automationDraftStore.setState((prev) => ({ ...EMPTY, session: prev.session + 1, savedEpoch: prev.savedEpoch }))
}

function liveInScope(scopeKey: string, id: string, session: number) {
  const partition = partitions.get(scopeKey)
  if (!partition) return false
  return (
    partition.state.session === session &&
    partition.state.draft?.id === id &&
    !partition.retiredIds.has(id)
  )
}

export function showAutomation(automation: Automation) {
  const owner = environmentView()
  const scopeKey = environmentScopeKey(owner)
  const partition = ensurePartition(scopeKey, owner)
  clearPartitionTimer(partition)
  partition.retiredIds.delete(automation.id)
  viewPresence.clearBackgroundNotice()
  updatePartitionState(scopeKey, (prev) => ({
    draft: automation,
    dirty: false,
    status: 'saved',
    error: '',
    remoteHint: '',
    session: prev.session + 1,
    lastSelfUpdatedAt: automation.updatedAt,
    savedEpoch: prev.savedEpoch,
  }))
}

export function discardAutomationDraft() {
  const scopeKey = environmentScopeKey()
  const partition = ensurePartition(scopeKey)
  clearPartitionTimer(partition)
  viewPresence.clearBackgroundNotice()
  updatePartitionState(scopeKey, (prev) => ({
    ...EMPTY,
    session: prev.session + 1,
    savedEpoch: prev.savedEpoch,
  }))
}

/** Mark the active dirty draft as conflicted and stop autosave from overwriting external updates. */
export function markAutomationConflict(message: string) {
  const scopeKey = environmentScopeKey()
  const partition = ensurePartition(scopeKey)
  clearPartitionTimer(partition)
  updatePartitionState(scopeKey, (prev) => {
    if (!prev.draft) return prev
    if (prev.status === 'conflict' && prev.remoteHint === message) return prev
    return {
      ...prev,
      status: 'conflict',
      remoteHint: message,
    }
  })
}

/** Server already removed this automation. Hide its draft and drop late writes. */
export function forgetAutomationDraft(id: string) {
  const scopeKey = environmentScopeKey()
  const partition = ensurePartition(scopeKey)
  partition.retiredIds.add(id)
  if (partition.state.draft?.id === id) discardAutomationDraft()
}

/** Explicit delete. A failed remove keeps the draft editable. */
export async function deleteAutomationDraft(id: string, remove: () => Promise<void>) {
  const owner = environmentView()
  const scopeKey = environmentScopeKey(owner)
  const partition = ensurePartition(scopeKey, owner)
  partition.retiredIds.add(id)
  try {
    await automationDraftStore.run(`automation:${scopeKey}:${id}`, async () => {})
    await withPinnedEnvironmentOwner(partition.owner, remove)
    partition.retiredIds.delete(id)
    if (partition.state.draft?.id === id) {
      clearPartitionTimer(partition)
      if (scopeKey === environmentScopeKey()) viewPresence.clearBackgroundNotice()
      updatePartitionState(scopeKey, (prev) => ({
        ...EMPTY,
        session: prev.session + 1,
        savedEpoch: prev.savedEpoch,
      }))
    }
  } catch (error) {
    partition.retiredIds.delete(id)
    throw error
  }
}

export function stageAutomationDraft(next: Automation) {
  const owner = environmentView()
  const scopeKey = environmentScopeKey(owner)
  const partition = ensurePartition(scopeKey, owner)
  const current = partition.state
  if (partition.retiredIds.has(next.id)) return
  if (current.draft && current.draft.id !== next.id) return
  const session = current.session
  const conflicted = current.status === 'conflict'
  updatePartitionState(scopeKey, (prev) => {
    if (prev.session !== session) return prev
    if (prev.draft && prev.draft.id !== next.id) return prev
    return {
      ...prev,
      draft: next,
      dirty: isTauriRuntime() ? true : prev.dirty,
      status: !isTauriRuntime()
        ? prev.status
        : prev.status === 'conflict'
          ? 'conflict'
          : prev.status === 'saving'
            ? 'saving'
            : 'pending',
    }
  })
  if (!isTauriRuntime() || conflicted) return
  clearPartitionTimer(partition)
  partition.saveTimer = setTimeout(() => {
    partition.saveTimer = null
    void flushAutomationDraftForScope(scopeKey).catch(() => {})
  }, AUTOMATION_SAVE_DEBOUNCE_MS)
}

async function writeAutomationSession(scopeKey: string, id: string, session: number) {
  const partition = partitions.get(scopeKey)
  if (!partition) return
  while (liveInScope(scopeKey, id, session) && isTauriRuntime()) {
    const snap = partition.state
    if (!snap.dirty || !snap.draft) {
      updatePartitionState(scopeKey, (prev) => {
        if (!liveInScope(scopeKey, id, session) || prev.dirty) return prev
        if (prev.status === 'saved' && prev.error === '' && prev.remoteHint === '') return prev
        return { ...prev, status: 'saved', error: '', remoteHint: '' }
      })
      if (!liveInScope(scopeKey, id, session) || partition.state.dirty) continue
      if (scopeKey === environmentScopeKey()) viewPresence.clearBackgroundNotice()
      return
    }
    const sent = snap.draft
    updatePartitionState(scopeKey, (prev) =>
      liveInScope(scopeKey, id, session) ? { ...prev, status: 'saving', error: '' } : prev,
    )
    if (!liveInScope(scopeKey, id, session)) return
    try {
      const saved = await withPinnedEnvironmentOwner(partition.owner, () =>
        automationApi.save(sent),
      )
      if (!liveInScope(scopeKey, id, session)) return
      updatePartitionState(scopeKey, (prev) => {
        if (!liveInScope(scopeKey, id, session) || !prev.draft) return prev
        if (prev.draft !== sent) {
          return { ...prev, lastSelfUpdatedAt: saved.updatedAt, remoteHint: '', status: 'saving' }
        }
        return {
          ...prev,
          draft: saved,
          dirty: false,
          status: 'saved',
          error: '',
          remoteHint: '',
          lastSelfUpdatedAt: saved.updatedAt,
          savedEpoch: prev.savedEpoch + 1,
        }
      })
      if (partition.state.draft === saved && !partition.state.dirty) {
        if (scopeKey === environmentScopeKey()) viewPresence.clearBackgroundNotice()
        return
      }
    } catch (err) {
      if (!liveInScope(scopeKey, id, session)) return
      const message = err instanceof Error ? err.message : String(err)
      updatePartitionState(scopeKey, (prev) =>
        liveInScope(scopeKey, id, session) ? { ...prev, status: 'error', error: message } : prev,
      )
      viewPresence.notifyIfUnmounted(message)
      throw err
    }
  }
}

async function drainAutomation(scopeKey: string, id: string, session: number) {
  if (!isTauriRuntime()) return
  for (;;) {
    try {
      await automationDraftStore.run(`automation:${scopeKey}:${id}`, () =>
        writeAutomationSession(scopeKey, id, session),
      )
    } catch (error) {
      const partition = partitions.get(scopeKey)
      const after = partition?.state
      if (!partition || !after || after.session !== session || after.draft?.id !== id || partition.retiredIds.has(id)) return
      throw error
    }
    const partition = partitions.get(scopeKey)
    const after = partition?.state
    if (!partition || !after || after.session !== session || after.draft?.id !== id || partition.retiredIds.has(id)) return
    if (after.status === 'error') throw new Error(after.error || 'save failed')
    if (after.status === 'conflict') throw new Error(after.remoteHint || 'conflict')
    if (!after.dirty) return
  }
}

function flushAutomationDraftForScope(scopeKey: string, options?: { force?: boolean }): Promise<void> {
  const partition = partitions.get(scopeKey)
  if (!partition) return Promise.resolve()
  clearPartitionTimer(partition)
  const start = partition.state
  const id = start.draft?.id
  if (!id) return Promise.resolve()
  if (partition.retiredIds.has(id)) return Promise.resolve()
  if (start.status === 'conflict' && !options?.force) {
    return Promise.reject(new Error(start.remoteHint || 'conflict'))
  }
  if (!start.dirty && start.status !== 'saving' && !(start.status === 'conflict' && options?.force)) {
    return Promise.resolve()
  }
  return drainAutomation(scopeKey, id, start.session)
}

/** Autosave, run, export, back, and page-leave all wait on this ordered writer. */
export function flushAutomationDraft(options?: { force?: boolean }): Promise<void> {
  return flushAutomationDraftForScope(environmentScopeKey(), options)
}
