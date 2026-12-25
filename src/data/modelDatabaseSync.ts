import { subscribeSettings } from '../api/settingsCache'
import { environmentReadScope, environmentView, requireCurrentView, subscribeReadScope } from '../api/environmentView'
import { api, type ModelDatabaseSnapshot } from '../api/tauri'
import { applyModelDatabaseSnapshot, getModelDatabaseSnapshot, resetModelDatabase } from './modelMatching'

/** Subscribe before reading, so updates cannot be lost while a window starts. */
export async function startModelDatabaseSync() {
  const recent = new Map<number, { snapshot: ModelDatabaseSnapshot; checked: number }>()
  let scope = environmentReadScope()
  let checked = 0
  let revalidate: ReturnType<typeof setTimeout> | undefined
  const stop = await api.onModelDatabaseChanged(snapshot => {
    if (scope !== environmentReadScope()) return
    clearTimeout(revalidate)
    applyModelDatabaseSnapshot(snapshot)
    checked = Date.now()
  })
  scope = environmentReadScope()
  let active = true
  let retry: (() => void) | undefined
  const read = async (startup = false) => {
    retry?.()
    retry = undefined
    const owner = environmentView()
    const connection = scope
    try {
      // Only revalidate data restored on this exact session. A public version
      // alone does not identify the user's local model overrides.
      const known = checked && !owner.primaryLocal ? getModelDatabaseSnapshot().snapshotId : undefined
      const next = await api.getModelDatabase(known)
      if (active && owner === environmentView() && connection === scope) {
        if (next) applyModelDatabaseSnapshot(next)
        else if (!known) throw new Error('Missing initial model database')
        checked = Date.now()
      }
    } catch (error) {
      if (!active || owner !== environmentView() || connection !== scope) return
      if (startup && owner.primaryLocal) throw error
      // A restored remote route may be offline. Retry after a successful host
      // settings refresh without blocking navigation back to a local project.
      retry = subscribeSettings(() => { void read() })
    }
  }
  const unsubscribe = subscribeReadScope(() => {
    clearTimeout(revalidate)
    retry?.()
    retry = undefined
    const next = environmentReadScope()
    const cached = recent.get(next)
    recent.delete(next)
    if (scope > 0 && checked && getModelDatabaseSnapshot().revision >= 0) {
      recent.clear() // one parked host in addition to the active one
      recent.set(scope, { snapshot: getModelDatabaseSnapshot(), checked })
    }
    scope = next
    checked = cached?.checked ?? 0
    resetModelDatabase(cached?.snapshot)
    // Events can be missed while this device isn't the visible editor. Bound
    // freshness from the last successful read, never from the last navigation.
    const remaining = checked + 60_000 - Date.now()
    // A multi-MB catalog can block every other RPC on a shared relay.
    // Let the interactive reads go first and cancel on a short visit.
    if (next <= 0 && !environmentView().primaryLocal) return
    const delay = Math.max(cached ? remaining : 0, environmentView().primaryLocal ? 0 : 8_000)
    if (delay > 0) revalidate = setTimeout(() => void read(), delay)
    else void read()
  })
  const dispose = () => {
    active = false
    clearTimeout(revalidate)
    recent.clear()
    retry?.()
    unsubscribe()
    stop()
  }
  try {
    // The local catalog is required at startup. Remote metadata is optional
    // while the editor opens and must not gate the window on a network round trip.
    if (environmentView().primaryLocal) await read(true)
    else if (scope > 0) void read()
    return dispose
  } catch (error) {
    dispose()
    throw error
  }
}

export async function updateModelDatabase() {
  const owner = environmentView()
  const connection = environmentReadScope()
  const snapshot = await api.updateModelDatabase()
  if (connection !== environmentReadScope()) throw new DOMException('Connection changed', 'AbortError')
  requireCurrentView(owner)
  applyModelDatabaseSnapshot(snapshot)
  return snapshot
}
