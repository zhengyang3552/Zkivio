import { useEffect, useMemo, useState, useSyncExternalStore } from 'react'
import { dockApi } from './api'
import { environmentReadScope, environmentView, subscribeReadScope } from '../../api/environmentView'

const REPOSITORIES_TTL_MS = 120_000
const MAX_CACHED_REPOSITORIES = 32
const sessionRepositoriesCache = new Map<string, { paths: string[]; checkedAt: number }>()

function rememberRepositories(key: string, paths: string[]) {
  sessionRepositoriesCache.delete(key)
  sessionRepositoriesCache.set(key, { paths, checkedAt: Date.now() })
  if (sessionRepositoriesCache.size > MAX_CACHED_REPOSITORIES) {
    sessionRepositoriesCache.delete(sessionRepositoriesCache.keys().next().value!)
  }
}

export function repositoryLabel(root: string, path: string) {
  return path === root
    ? root.split(/[\\/]/).filter(Boolean).pop() ?? root
    : path.slice(root.length).replace(/^[\\/]+/, '')
}

export function useProjectRepositories(root: string, enabled: boolean, scope = '') {
  const owner = environmentView()
  const session = useSyncExternalStore(subscribeReadScope, environmentReadScope)
  const cacheKey = session > 0 && root ? JSON.stringify([session, root]) : null
  const warmPaths = cacheKey ? sessionRepositoriesCache.get(cacheKey)?.paths : undefined
  const [loaded, setLoaded] = useState<{ owner: typeof owner; root: string; paths: string[] }>()
  const [choice, setChoice] = useState<{ owner: typeof owner; root: string; scope: string; path: string }>()
  useEffect(() => {
    if (!enabled || !root) return
    let epoch = 0
    const refresh = (force = false) => {
      if (!force && cacheKey) {
        const cached = sessionRepositoriesCache.get(cacheKey)
        if (cached && Date.now() - cached.checkedAt < REPOSITORIES_TTL_MS) {
          setLoaded({ owner, root, paths: cached.paths })
          return
        }
      }
      const ticket = ++epoch
      void dockApi.projectRepositories(root).then(paths => {
        if (ticket === epoch && environmentView() === owner && environmentReadScope() === session) {
          if (cacheKey) rememberRepositories(cacheKey, paths)
          setLoaded({ owner, root, paths })
        }
      }).catch(() => {
        // Old peers can still work with the project root. Keep a previously
        // selected repository on transient failure rather than retargeting writes.
      })
    }
    refresh(false)
    const forceRefresh = () => refresh(true)
    window.addEventListener('focus', forceRefresh)
    return () => { epoch++; window.removeEventListener('focus', forceRefresh) }
  }, [root, enabled, owner, session, cacheKey])
  return useMemo(() => {
    const paths = loaded?.root === root && loaded.owner === owner
      ? loaded.paths
      : warmPaths ?? []
    const selected = choice?.root === root && choice.owner === owner && choice.scope === scope ? choice.path : root
    const repositories = [...new Set([root, ...paths, selected])]
    return {
      root,
      selected,
      relative: selected === root ? undefined : repositoryLabel(root, selected),
      repositories,
      select(path: string) {
        if (owner === environmentView() && repositories.includes(path)) setChoice({ owner, root, scope, path })
      },
    }
  }, [root, owner, scope, loaded, warmPaths, choice])
}

export type ProjectRepositories = ReturnType<typeof useProjectRepositories>
