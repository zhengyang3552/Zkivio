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
const MAX_CACHED_CAPABILITIES = 32
const CAPABILITIES_TTL_MS = 120_000
const sessionCapabilities = new Map<string, { rights: Rights; checkedAt: number }>()

function rememberCapabilities(cacheKey: string, rights: Rights) {
  sessionCapabilities.delete(cacheKey)
  sessionCapabilities.set(cacheKey, { rights, checkedAt: Date.now() })
  if (sessionCapabilities.size > MAX_CACHED_CAPABILITIES) {
    sessionCapabilities.delete(sessionCapabilities.keys().next().value!)
  }
}

// This only controls affordances. The host authenticates every individual operation.
export function useDockCapabilities(workdir: string) {
  const session = useSyncExternalStore(subscribeReadScope, environmentReadScope)
  const owner = useSyncExternalStore(subscribeEnvironmentView, environmentView, environmentView)
  const local = isEmbeddedDock()
  const key = JSON.stringify([owner.revision, session, workdir])
  const cacheKey = session > 0 && workdir ? JSON.stringify([session, workdir]) : null
  const warmEntry = !local && cacheKey ? sessionCapabilities.get(cacheKey) : undefined
  const [result, setResult] = useState<{ key: string; rights: Rights }>()
  useEffect(() => {
    if (local || !workdir) return
    let disposed = false
    function refresh(force = false) {
      if (!force && cacheKey) {
        const cached = sessionCapabilities.get(cacheKey)
        if (cached && Date.now() - cached.checkedAt < CAPABILITIES_TTL_MS) {
          setResult({ key, rights: cached.rights })
          return
        }
      }
      let request = inflight.get(key)
      if (!request) {
        request = entityInvokeFor(owner)<Rights>('dock_capabilities', { workdir })
          .then(value => {
            const rights = {
              fileWrite: value.fileWrite === true, gitWrite: value.gitWrite === true,
              pullRequestWrite: value.pullRequestWrite === true, terminal: value.terminal === true,
            }
            if (cacheKey && session === environmentReadScope()) rememberCapabilities(cacheKey, rights)
            return rights
          })
          .catch(() => unavailable)
          .finally(() => inflight.delete(key))
        inflight.set(key, request)
      }
      void request.then(rights => {
        if (!disposed && owner === environmentView() && session === environmentReadScope()) setResult({ key, rights })
      })
    }
    refresh(false)
    const forceRefresh = () => refresh(true)
    window.addEventListener('focus', forceRefresh)
    window.addEventListener('online', forceRefresh)
    const stop = listen('chat-protocol-channel-reset', forceRefresh).catch(() => undefined)
    return () => {
      disposed = true
      window.removeEventListener('focus', forceRefresh)
      window.removeEventListener('online', forceRefresh)
      void stop.then(unlisten => unlisten?.())
    }
  }, [local, key, cacheKey, workdir, owner, session])
  const current = local
    ? embedded
    : result?.key === key
      ? result.rights
      : warmEntry?.rights
  return { ...(current ?? unavailable), loading: !!workdir && !current }
}
