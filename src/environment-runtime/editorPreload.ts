import { editorOwner } from './navigation'
import { getSharedEnvironmentRegistry, type EnvironmentRegistry } from './registry'
import { isListScrolling } from './scrollIdle'
import type { EnvironmentRpcSession } from './session'
import { matchesTarget } from './targetedCommand'

const PRELOAD_TTL_MS = 3_000
const sidebar = { offset: 0, limit: 80, sidebar: true }

interface Preload {
  session: EnvironmentRpcSession
  valid: () => boolean
  reads: Map<string, Promise<unknown>>
  discard: () => void
}
const pending = new WeakMap<EnvironmentRegistry, Preload>()

// The shell already keeps connections warm. Spend at most two ordinary
// read-only requests on one likely destination. Never change the editor route.
export function preloadEditor(id: string, registry = getSharedEnvironmentRegistry()) {
  if (!id || document.hidden || isListScrolling() || editorOwner(registry) === id ||
    registry.isEmbeddedPrimaryLocal(id)) return
  const snapshot = registry.getSnapshot()
  const supervisor = registry.getSupervisor(id)
  if (!snapshot.entries.some(entry => entry.enabled && entry.target.environmentId === id) ||
    supervisor?.getState().phase !== 'connected') return
  const session = supervisor.getSession()
  if (!session || !matchesTarget(id, session)) return
  const shell = registry.getShellController(id)
  const baseline = shell?.getState()
  if (shell && (!baseline?.snapshot || baseline.status !== 'live')) return
  const old = pending.get(registry)
  if (old?.session === session && old.valid()) return
  old?.discard()

  const expires = Date.now() + PRELOAD_TTL_MS
  const reads = new Map<string, Promise<unknown>>()
  const abort = new AbortController()
  const valid = () => Date.now() < expires && !abort.signal.aborted &&
    supervisor.getState().phase === 'connected' && registry.getSupervisor(id)?.getSession() === session &&
    registry.getShellController(id)?.getState() === baseline
  const discard = () => {
    clearTimeout(timer)
    stop?.()
    if (pending.get(registry)?.session === session) pending.delete(registry)
    abort.abort()
  }
  const timer = setTimeout(discard, PRELOAD_TTL_MS)
  const stop = shell?.subscribe(() => { if (!valid()) discard() })
  pending.set(registry, { session, reads, valid, discard })
  for (const [cmd, args] of [['chat_get_projects', {}], ['chat_get_conversations', sidebar]] as const) {
    reads.set(cmd, session.invokeRpc(cmd, args, { signal: abort.signal }).catch(() => undefined))
  }
}

// Only the first foreground request for the exact same query can take a
// result. Any refresh, failed prediction, session change or shell delta goes live.
export function takeEditorPreload(registry: EnvironmentRegistry, session: EnvironmentRpcSession,
  cmd: string, args: Record<string, unknown>) {
  const entry = pending.get(registry)
  if (!entry || entry.session !== session) return
  if (!entry.valid()) {
    entry.discard()
    return
  }
  const projects = cmd === 'chat_get_projects' && Object.keys(args).length === 0
  const rows = cmd === 'chat_get_conversations' && args.offset === sidebar.offset &&
    args.limit === sidebar.limit && args.sidebar === true && Object.keys(args).length === 3
  if (!projects && !rows) return
  const result = entry.reads.get(cmd)
  if (!result) return
  entry.reads.delete(cmd)
  return result.then(data => {
    if (!entry.valid() || !data || typeof data !== 'object' || !('success' in data) || !data.success) return
    return data
  })
}
