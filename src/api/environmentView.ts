/**
 * The open editor owns its draft and stream. Keep its device ID for storage,
 * and a separate view identity to discard old completions even after A → B → A.
 * Replacing a connection to the same environment does not change either.
 */
export interface EnvironmentView {
  readonly environmentId: string
  readonly revision: number
  readonly primaryLocal: boolean
}

let view: EnvironmentView = { environmentId: '', revision: 0, primaryLocal: true }
const listeners = new Set<() => void>()

export function environmentView(): EnvironmentView {
  return view
}

// Only execution choices are host-scoped. Keep existing desktop keys for the
// primary device and leave window layout / appearance independent of the route.
export function executionPreferenceKey(key: string): string {
  return view.primaryLocal || !view.environmentId ? key : key + ':' + view.environmentId
}

export function subscribeEnvironmentView(listener: () => void): () => void {
  listeners.add(listener)
  return () => { listeners.delete(listener) }
}

export function selectEnvironmentView(environmentId: string, primaryLocal = false): void {
  if (view.environmentId === environmentId && view.primaryLocal === primaryLocal) return
  view = { environmentId, primaryLocal, revision: view.revision + 1 }
  for (const listener of [...listeners]) listener()
}

export function requireCurrentView(target: EnvironmentView, environmentId = target.environmentId): void {
  if (target !== view || target.environmentId !== environmentId) {
    throw new DOMException('请返回原页面查看操作结果。', 'AbortError')
  }
}
