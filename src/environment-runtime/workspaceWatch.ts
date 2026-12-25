import { environmentReadScope, environmentView, subscribeReadScope } from '../api/environmentView'
import { editorOwner } from './navigation'
import { getSharedEnvironmentRegistry } from './registry'
import type { EnvironmentRpcSession } from './session'
import { matchesTarget } from './targetedCommand'

let nextWatch = 0
const active = new WeakMap<EnvironmentRpcSession, () => void>()

// A socket supports one foreground file pane. Never send new frame types
// until hello confirms support: older hosts close on unknown frames.
export function watchRemoteDirectories(
  workdir: string,
  paths: string[],
  notify: (state: 'ready' | 'changed' | 'unavailable') => void,
  registry = getSharedEnvironmentRegistry(),
) {
  const view = environmentView()
  const scope = environmentReadScope()
  const id = view.environmentId
  const session = registry.getSupervisor(id)?.getSession()
  if (!session?.ready || !id || scope <= 0 || paths.length > 16 || editorOwner(registry) !== id ||
    registry.isEmbeddedPrimaryLocal(id) || !matchesTarget(id, session)) return () => {}

  const watchId = ++nextWatch
  let sent = false
  let ready = false
  let stopped = false
  let timer: ReturnType<typeof setTimeout> | undefined
  let unsubscribe: (() => void) | undefined
  const current = () => !stopped && view === environmentView() && scope === environmentReadScope() &&
    editorOwner(registry) === id && registry.getSupervisor(id)?.getSession() === session
  const detach = subscribeReadScope(() => { if (!current()) stop() })
  function stop() {
    if (stopped) return
    stopped = true
    clearTimeout(timer)
    detach()
    unsubscribe?.()
    if (sent && session) {
      active.delete(session)
      try { session.sendFrame({ type: 'workspace_unwatch' }) } catch { /* socket already closed */ }
    }
  }
  function fallback() {
    const wasCurrent = current()
    stop()
    if (wasCurrent) notify('unavailable')
  }
  void session.ready.then(hello => {
    if (!current() || !hello.workspaceWatch) return stop()
    active.get(session)?.()
    active.set(session, fallback)
    sent = true
    unsubscribe = session.subscribeFrames(frame => {
      if (!current() || frame.type !== 'workspace_activity' || frame.id !== watchId) return
      if (!ready && frame.state === 'ready') {
        ready = true
        clearTimeout(timer)
        notify('ready')
      } else if (ready && frame.state === 'changed') notify('changed')
      else fallback()
    })
    timer = setTimeout(fallback, 4_000)
    session.sendFrame({ type: 'workspace_watch', id: watchId, workdir, paths })
  }).catch(fallback)
  return stop
}
