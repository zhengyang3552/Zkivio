import { useEffect, useMemo, useState } from 'react'
import { dockApi } from './api'
import { environmentView } from '../../api/environmentView'

export function repositoryLabel(root: string, path: string) {
  return path === root
    ? root.split(/[\\/]/).filter(Boolean).pop() ?? root
    : path.slice(root.length).replace(/^[\\/]+/, '')
}

export function useProjectRepositories(root: string, enabled: boolean, scope = '') {
  const owner = environmentView()
  const [loaded, setLoaded] = useState<{ owner: typeof owner; root: string; paths: string[] }>()
  const [choice, setChoice] = useState<{ owner: typeof owner; root: string; scope: string; path: string }>()
  useEffect(() => {
    if (!enabled || !root) return
    let epoch = 0
    const refresh = () => {
      const ticket = ++epoch
      void dockApi.projectRepositories(root).then(paths => {
        if (ticket === epoch && environmentView() === owner) setLoaded({ owner, root, paths })
      }).catch(() => {
        // Old peers can still work with the project root. Keep a previously
        // selected repository on transient failure rather than retargeting writes.
      })
    }
    refresh()
    window.addEventListener('focus', refresh)
    return () => { epoch++; window.removeEventListener('focus', refresh) }
  }, [root, enabled, owner])
  return useMemo(() => {
    const paths = loaded?.root === root && loaded.owner === owner ? loaded.paths : []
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
  }, [root, owner, scope, loaded, choice])
}

export type ProjectRepositories = ReturnType<typeof useProjectRepositories>
