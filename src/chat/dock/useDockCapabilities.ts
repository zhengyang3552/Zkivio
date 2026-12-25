import { useEffect, useState, useSyncExternalStore } from 'react'
import { canUseHostDialogs, entityInvokeFor, listen } from '../../api/environmentIpc'
import { environmentReadScope, environmentView, subscribeEnvironmentView, subscribeReadScope } from '../../api/environmentView'
import { isRemoteWebSession } from '../../api/remoteBridge'

export function isEmbeddedDock() {
  return environmentView().primaryLocal && canUseHostDialogs() && !isRemoteWebSession()
}

type Rights = Record<'fileWrite' | 'gitWrite' | 'pullRequestWrite' | 'terminal', boolean>
const embedded: Rights = { fileWrite: true, gitWrite: true, pullRequestWrite: true, terminal: true }
const unavailable: Rights = { fileWrite: false, gitWrite: false, pullRequestWrite: false, terminal: false }
const inflight = new Map<string, Promise<Rights>>()

// This only controls affordances. The host authenticates every individual operation.
export function useDockCapabilities(workdir: string) {
  const session = useSyncExternalStore(subscribeReadScope, environmentReadScope)
  const owner = useSyncExternalStore(subscribeEnvironmentView, environmentView, environmentView)
  const local = isEmbeddedDock()
  const key = JSON.stringify([owner.revision, session, workdir])
  const [result, setResult] = useState<{ key: string; rights: Rights }>()
  useEffect(() => {
    if (local || !workdir) return
    let disposed = false
    function refresh() {
      let request = inflight.get(key)
      if (!request) {
        request = entityInvokeFor(owner)<Rights>('dock_capabilities', { workdir })
          .then(value => ({
            fileWrite: value.fileWrite === true, gitWrite: value.gitWrite === true,
            pullRequestWrite: value.pullRequestWrite === true, terminal: value.terminal === true,
          }))
          .catch(() => unavailable)
          .finally(() => inflight.delete(key))
        inflight.set(key, request)
      }
      void request.then(rights => {
        if (!disposed && owner === environmentView() && session === environmentReadScope()) setResult({ key, rights })
      })
    }
    refresh()
    window.addEventListener('focus', refresh)
    window.addEventListener('online', refresh)
    const stop = listen('chat-protocol-channel-reset', refresh).catch(() => undefined)
    return () => {
      disposed = true
      window.removeEventListener('focus', refresh)
      window.removeEventListener('online', refresh)
      void stop.then(unlisten => unlisten?.())
    }
  }, [local, key, workdir, owner, session])
  const current = local ? embedded : result?.key === key ? result.rights : undefined
  return { ...(current ?? unavailable), loading: !!workdir && !current }
}
