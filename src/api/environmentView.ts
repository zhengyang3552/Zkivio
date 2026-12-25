import type { RemoteSessionTier } from './environmentContracts'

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

/**
 * Capability summary of the active environment/session, decoupled from
 * `EnvironmentView` identity so WS `hello` capability updates never abort
 * in-flight requests or reset drafts on reconnect.
 */
export interface EnvironmentCapabilityState {
  readonly sessionTier: RemoteSessionTier
  readonly hostPhysicalTools: boolean
}

let view: EnvironmentView = { environmentId: '', revision: 0, primaryLocal: true }
let capabilities: EnvironmentCapabilityState = {
  sessionTier: 'local_admin',
  hostPhysicalTools: true,
}
const listeners = new Set<() => void>()
const capabilityListeners = new Set<() => void>()

export function environmentView(): EnvironmentView {
  return view
}

export function environmentCapabilities(): EnvironmentCapabilityState {
  return capabilities
}

export function subscribeEnvironmentCapabilities(listener: () => void): () => void {
  capabilityListeners.add(listener)
  return () => { capabilityListeners.delete(listener) }
}

export function setEnvironmentCapabilities(next: Partial<EnvironmentCapabilityState>): void {
  const sessionTier = next.sessionTier ?? capabilities.sessionTier
  const hostPhysicalTools = next.hostPhysicalTools ?? capabilities.hostPhysicalTools
  if (
    capabilities.sessionTier === sessionTier &&
    capabilities.hostPhysicalTools === hostPhysicalTools
  ) {
    return
  }
  capabilities = { sessionTier, hostPhysicalTools }
  for (const listener of [...capabilityListeners]) listener()
}

// Only execution choices are host-scoped. Keep existing desktop keys for the
// primary device and leave window layout / appearance independent of the route.
export function executionPreferenceKey(key: string): string {
  return view.primaryLocal || !view.environmentId ? key : key + ':' + view.environmentId
}

export function environmentScopeKey(target: EnvironmentView = view): string {
  return target.primaryLocal || !target.environmentId ? 'local' : `env:${target.environmentId}`
}

export function subscribeEnvironmentView(listener: () => void): () => void {
  listeners.add(listener)
  return () => { listeners.delete(listener) }
}

// A connected host may outlive its editor. Reuse display data only for the
// same verified session. The opaque serial neither retains nor exposes credentials.
const sessions = new WeakMap<object, { environmentId: string; scope: number }>()
let serial = 0
let scope = 0
const scopeListeners = new Set<() => void>()
export function environmentReadScope() { return scope }
export function subscribeReadScope(listener: () => void) {
  scopeListeners.add(listener)
  return () => { scopeListeners.delete(listener) }
}

export function selectEnvironmentView(
  environmentId: string,
  primaryLocal = false,
  session?: object | null,
  nextCapabilities?: Partial<EnvironmentCapabilityState>,
): void {
  const changed = view.environmentId !== environmentId || view.primaryLocal !== primaryLocal
  let nextScope = -(view.revision + Number(changed))
  if (session) {
    const known = sessions.get(session)
    nextScope = known?.environmentId === environmentId ? known.scope : ++serial
    sessions.set(session, { environmentId, scope: nextScope })
  }
  if (nextCapabilities) {
    setEnvironmentCapabilities(nextCapabilities)
  } else if (changed) {
    setEnvironmentCapabilities({
      sessionTier: primaryLocal ? 'local_admin' : 'owner_full_device',
      hostPhysicalTools: primaryLocal,
    })
  }
  if (!changed && scope === nextScope) return
  scope = nextScope
  if (changed) {
    view = { environmentId, primaryLocal, revision: view.revision + 1 }
  }
  for (const listener of [...scopeListeners]) listener()
  if (changed) for (const listener of [...listeners]) listener()
}

export function requireCurrentView(target: EnvironmentView, environmentId = target.environmentId): void {
  if (target !== view || target.environmentId !== environmentId) {
    throw new DOMException('请返回原页面查看操作结果。', 'AbortError')
  }
}
