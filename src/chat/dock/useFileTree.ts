// 文件树数据 hook：懒加载 + 搜索 + 增删改 + workspace-activity 失效。
// 请求去重用 ref 内同步记录（同一 render 周期内的重复调用也会被挡），
// 按路径比较在途请求对象，丢弃乱序/过期响应（树重置后旧响应不会污染新树）。
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { environmentReadScope, environmentView, subscribeEnvironmentView, subscribeReadScope } from '../../api/environmentView'
import { ConnectionTransientError, watchRemoteDirectories } from '../../environment-runtime/public/index'
import { measureChatSurface } from '../chatPerformanceProbe'
import { dockApi } from './api'
import {
  ancestorsOf,
  applyListResponse,
  createRootNode,
  joinPath,
  markNodeLoading,
  parentDirOf,
  ROOT_PATH,
  type FileTreeNodes,
} from './fileTreeModel'
import type { DockFsEntry, DockFsEntryKind } from '../../api/dockContracts'
import { pollVisibleWorkspace } from './workspacePolling'
import { workspaceActivity } from './workspaceActivity'

const REMOTE_DENIED = 'remote-directory-denied'
const SEARCH_DEBOUNCE_MS = 180
/** 单事件变更路径达到该数量即放弃定向刷新，整树可见部分重载。 */
const TARGETED_REFRESH_LIMIT = 64

// Only park completed directory metadata. The owning session and the
// server-resolved root must both match before we paint it again.
const parkedTrees = new Map<string, { nodes: FileTreeNodes; size: number; expires: number }>()
function parkTree(key: string, nodes: FileTreeNodes) {
  parkedTrees.delete(key)
  if (!nodes[ROOT_PATH]?.loaded) return
  let size = 0
  for (const path in nodes) {
    if (++size > 5000 || nodes[path].error || nodes[path].loading) return
  }
  parkedTrees.set(key, { nodes, size, expires: Date.now() + 300_000 })
  let total = 0
  for (const tree of parkedTrees.values()) total += tree.size
  for (const [old, tree] of parkedTrees) {
    if (total <= 5000 && parkedTrees.size <= 2) break
    parkedTrees.delete(old)
    total -= tree.size
  }
}

type LoadOptions = {
  force?: boolean
  silent?: boolean
  /** A root read can also satisfy these visible branches. */
  branches?: Set<string>
}

function visibleExpansion(paths: ReadonlySet<string>, limit = 16) {
  return [...paths].filter(path => path && path.length <= 4096 &&
    ancestorsOf(path).every(parent => paths.has(parent)))
    .sort((a, b) => a.length - b.length).slice(0, limit)
}

export type UseFileTreeOptions = {
  workdir: string
  active: boolean
  showHidden: boolean
  /** 受控展开集合（持久化在 Chat.tsx），失效刷新只碰已展开且已加载的目录。 */
  expandedPaths: ReadonlySet<string>
}

export function useFileTree({ workdir, active, showHidden, expandedPaths }: UseFileTreeOptions) {
  const [nodes, setNodes] = useState<FileTreeNodes>(() => ({ [ROOT_PATH]: createRootNode() }))
  const [searchQuery, setSearchQuery] = useState('')
  const [searchResults, setSearchResults] = useState<DockFsEntry[] | null>(null)
  const [searchTruncated, setSearchTruncated] = useState(false)
  const [searching, setSearching] = useState(false)

  const nodesRef = useRef(nodes)
  const commitNodes = useCallback((next: FileTreeNodes) => {
    if (nodesRef.current === next) return
    nodesRef.current = next
    setNodes(next)
  }, [])
  // A drag/drop or delete may issue several requests. Retire the entire batch on
  // navigation, including an A → B → A round trip with identical directory names.
  const owner = useSyncExternalStore(subscribeEnvironmentView, environmentView, environmentView)
  const session = useSyncExternalStore(subscribeReadScope, environmentReadScope)
  const target = useMemo(() => ({
    owner, workdir, session, showHidden,
    key: session > 0 && workdir ? JSON.stringify([session, owner.environmentId, workdir, showHidden]) : null,
  }), [owner, workdir, session, showHidden])
  const mounted = useRef<typeof target | null>(null)
  useLayoutEffect(() => {
    mounted.current = target
    return () => { mounted.current = null }
  }, [target])
  const current = useCallback(() => mounted.current === target && environmentView() === target.owner && environmentReadScope() === target.session, [target])
  const requireWorkdir = useCallback(() => {
    if (!current() || !workdir) throw new DOMException('File tree changed', 'AbortError')
    return workdir
  }, [current, workdir])
  const activeRef = useRef(active)
  activeRef.current = active
  const expandedRef = useRef(expandedPaths)
  expandedRef.current = expandedPaths
  const inFlightRef = useRef(new Map<string, { repeat: boolean; done: Promise<void> }>())
  const dirtyRef = useRef(false)
  const supportsExpansion = useRef<boolean>()
  const readSequence = useRef(0)

  const loadChildren = useCallback(
    async (path: string, options: LoadOptions = {}) => {
      const { force = false, silent = false } = options
      if (!workdir || !current()) return
      const node = nodesRef.current[path]
      if (node?.kind !== 'dir') return
      const reads = inFlightRef.current
      const pending = reads.get(path)
      if (pending) {
        // A write or file event during a read must still be observed after it.
        if (force && silent) pending.repeat = true
        return pending.done
      }
      if (!force && node.loaded && !node.error) return

      const request = { repeat: false, done: Promise.resolve() }
      reads.set(path, request)
      if (!silent) commitNodes(markNodeLoading(nodesRef.current, path, true))
      const valid = () => current() && reads.get(path) === request && !!nodesRef.current[path]
      request.done = (async () => {
        try {
          do {
            request.repeat = false
            const finish = measureChatSurface('device-directory-read', null, path === ROOT_PATH ? 'root' : 'child')
            try {
              const sequence = ++readSequence.current
              const batch = options.branches && reads.size === 1 ? visibleExpansion(options.branches) : []
              const read = () => dockApi.fsList(workdir, path, 1000, target.showHidden, batch.length ? batch : undefined)
              const result = await read().catch(async error => {
                if (target.owner.primaryLocal || !(error instanceof ConnectionTransientError)
                  || !['transport', 'timeout', 'network'].includes(error.reason)) throw error
                await new Promise(resolve => setTimeout(resolve, 400))
                if (!valid() || !activeRef.current) throw error
                return read()
              })
              if (!valid()) return
              // A manual expand or post-write read has priority over a slower batch.
              if (batch.length) supportsExpansion.current = result.expanded !== undefined
              const expanded = batch.length && sequence === readSequence.current && !request.repeat
                ? result.expanded?.filter(dir => batch.includes(dir.path) && expandedRef.current.has(dir.path))
                : undefined
              commitNodes(applyListResponse(nodesRef.current, path, result.entries, expanded,
                merged => options.branches?.delete(merged)))
            } catch (err) {
              if (!valid()) return
              const denied = !target.owner.primaryLocal && err instanceof Error && 'status' in err && err.status === 403
              const message = denied ? REMOTE_DENIED : err instanceof Error ? err.message : String(err)
              if (denied) request.repeat = false
              // A cached listing cannot establish continued access.
              const cleared = applyListResponse(nodesRef.current, path, [])
              commitNodes(markNodeLoading(cleared, path, false, message))
            } finally {
              finish()
            }
          } while (request.repeat && valid())
        } finally {
          if (reads.get(path) === request) reads.delete(path)
        }
      })()
      return request.done
    },
    [commitNodes, current, workdir, target],
  )

  /** 根目录 + 所有已展开且已加载的目录，静默强制重载。 */
  const refreshVisible = useCallback(async () => {
    const currentNodes = nodesRef.current
    const branches = new Set<string>()
    for (const path of expandedRef.current) {
      const node = currentNodes[path]
      if (node?.kind === 'dir' && node.loaded && ancestorsOf(path).every(parent => expandedRef.current.has(parent))) {
        branches.add(path)
      }
    }
    // Older hosts ignore the optional field and return an ordinary root.
    // Keep their existing two-worker fallback after the first response.
    const batch = !owner.primaryLocal && supportsExpansion.current !== false && branches.size > 0
    if (batch) await loadChildren(ROOT_PATH, { force: true, silent: true, branches })
    const targets = batch ? [...branches] : [ROOT_PATH, ...branches]
    let next = 0
    async function worker() {
      while (activeRef.current && next < targets.length && current()) {
        const path = targets[next++]
        if (path !== ROOT_PATH && (!expandedRef.current.has(path) ||
          !ancestorsOf(path).every(parent => expandedRef.current.has(parent)))) continue
        await loadChildren(path, { force: true, silent: true })
      }
    }
    await Promise.all([worker(), worker()])
  }, [loadChildren, current, owner.primaryLocal])

  // Reset before paint so two hosts with the same path never share a frame.
  useLayoutEffect(() => {
    inFlightRef.current.clear()
    supportsExpansion.current = undefined
    const cached = target.key ? parkedTrees.get(target.key) : undefined
    if (target.key) parkedTrees.delete(target.key)
    const restored = cached && cached.expires > Date.now() ? cached.nodes : null
    nodesRef.current = restored ?? { [ROOT_PATH]: createRootNode() }
    setNodes(nodesRef.current)
    setSearchResults(null)
    dirtyRef.current = !!restored
    return () => {
      if (target.key && (environmentView() !== target.owner || environmentReadScope() === target.session)) {
        parkTree(target.key, nodesRef.current)
      }
    }
  }, [target])
  useLayoutEffect(() => { setSearchQuery('') }, [owner, session, workdir])

  // active 由 false → true：冲刷非激活期攒下的脏标记；首次激活时补加载根。
  useEffect(() => {
    if (!active || !workdir) {
      if (!workspaceActivity.isAvailable()) dirtyRef.current = true
      return
    }
    const root = nodesRef.current[ROOT_PATH]
    if (root && !root.loaded && !root.loading) {
      dirtyRef.current = false
      void loadChildren(ROOT_PATH, { branches: owner.primaryLocal ? undefined : new Set(expandedRef.current) })
    } else if (dirtyRef.current) {
      dirtyRef.current = false
      refreshVisible()
    }
  }, [active, workdir, loadChildren, refreshVisible, owner.primaryLocal])

  // 恢复时分批读取，给用户点击展开和聊天留出带宽。
  // 失败保留错误行等待显式重试，隐藏面板和折叠祖先下的目录不触发读取。
  useEffect(() => {
    if (!active || !workdir) return
    for (const path of expandedPaths) {
      if (inFlightRef.current.size >= 2) break
      const node = nodes[path]
      if (!node || node.kind !== 'dir' || node.loaded || node.loading || node.error) continue
      if (!ancestorsOf(path).every((ancestor) => expandedPaths.has(ancestor))) continue
      void loadChildren(path)
    }
  }, [active, workdir, nodes, expandedPaths, loadChildren])

  // workspace-activity 失效：changedPaths 映射到父目录定向刷新；git-only 事件忽略；
  // 事件过多或截断 → 可见部分整体刷新。非激活期只攒脏标记。
  useEffect(() => {
    if (!workdir) return
    return workspaceActivity.subscribe(workdir, (activity) => {
      if (!activity.fs && activity.git) return
      if (!activeRef.current) {
        dirtyRef.current = true
        return
      }
      if (activity.truncated || activity.changedPaths.length >= TARGETED_REFRESH_LIMIT) {
        refreshVisible()
        return
      }
      const dirs = new Set<string>()
      const currentNodes = nodesRef.current
      for (const changed of activity.changedPaths) {
        const parent = parentDirOf(changed)
        dirs.add(parent)
        // 变更路径本身是已加载目录（被整个删掉/改名）时也刷它自身。
        if (currentNodes[changed]?.kind === 'dir') dirs.add(changed)
      }
      for (const dir of dirs) {
        const node = currentNodes[dir]
        if (!node || (!node.loaded && !inFlightRef.current.has(dir))) continue
        if (dir !== ROOT_PATH && !expandedRef.current.has(dir)) continue
        void loadChildren(dir, { force: true, silent: true })
      }
    })
  }, [workdir, loadChildren, refreshVisible])

  // A new Set with the same visible paths must not re-open a native watcher.
  // The 17th path means the visible set exceeds the host budget.
  const watchPaths = useMemo(() => {
    if (owner.primaryLocal || !active) return '[]'
    // Ignore remembered directories that have disappeared. A watch on the
    // parent picks them up if they are later recreated.
    const visible = nodes[ROOT_PATH].loaded
      ? new Set([...expandedPaths].filter(path => nodes[path]?.kind === 'dir'))
      : expandedPaths
    return JSON.stringify(visibleExpansion(visible, 17).sort())
  }, [active, expandedPaths, nodes, owner.primaryLocal])
  const accessDenied = nodes[ROOT_PATH]?.error === REMOTE_DENIED
  useEffect(() => {
    if (!active || !workdir || accessDenied || workspaceActivity.isAvailable()) return
    const paths: string[] = JSON.parse(watchPaths)
    const poll = () => pollVisibleWorkspace(async () => {
      const before = nodesRef.current
      await refreshVisible()
      return nodesRef.current !== before
    })
    if (owner.primaryLocal || session <= 0 || paths.length > 16) return poll()
    let stopPolling: (() => void) | undefined = poll()
    let unwatch: (() => void) | undefined
    let live = false
    let refreshing = false
    let dirty = false
    let disposed = false
    async function reconcile() {
      if (disposed || !current()) return
      dirty = true
      if (refreshing || document.hidden) return
      refreshing = true
      try {
        while (dirty && !disposed && current() && !document.hidden) {
          dirty = false
          await refreshVisible()
        }
      } finally {
        refreshing = false
      }
    }
    function sync() {
      unwatch?.()
      live = false
      if (document.hidden || !current()) return
      stopPolling ??= poll()
      unwatch = watchRemoteDirectories(workdir, paths, state => {
        if (state === 'ready') {
          live = true
          stopPolling?.()
          stopPolling = undefined
        } else if (state === 'unavailable') {
          live = false
          stopPolling ??= poll()
        }
        // The first read may have raced installation. Reconcile that gap
        // without making navigation wait for a watch acknowledgement.
        void reconcile()
      })
    }
    function focus() {
      if (live) void reconcile()
    }
    sync()
    document.addEventListener('visibilitychange', sync)
    window.addEventListener('focus', focus)
    return () => {
      disposed = true
      unwatch?.()
      stopPolling?.()
      document.removeEventListener('visibilitychange', sync)
      window.removeEventListener('focus', focus)
    }
  }, [active, workdir, watchPaths, current, refreshVisible, owner.primaryLocal, session, accessDenied])

  // 搜索（180ms 去抖）。空串退出搜索态。
  useEffect(() => {
    const query = searchQuery.trim()
    if (!query || !workdir) {
      setSearchResults(null)
      setSearchTruncated(false)
      setSearching(false)
      return
    }
    let cancelled = false
    setSearching(true)
    const timer = window.setTimeout(() => {
      if (!current()) return
      dockApi
        .fsSearch(workdir, query, 200, showHidden)
        .then((result) => {
          if (cancelled || !current()) return
          setSearchResults(result.entries)
          setSearchTruncated(result.truncated)
          setSearching(false)
        })
        .catch(() => {
          if (cancelled || !current()) return
          setSearchResults([])
          setSearchTruncated(false)
          setSearching(false)
        })
    }, SEARCH_DEBOUNCE_MS)
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [searchQuery, workdir, showHidden, current])

  const refreshAfterWrite = useCallback(async (...paths: string[]) => {
    requireWorkdir()
    await Promise.all(paths.map(path => loadChildren(path, { force: true, silent: true })))
    requireWorkdir()
  }, [loadChildren, requireWorkdir])

  const createEntry = useCallback(
    async (parentPath: string, name: string, kind: DockFsEntryKind): Promise<string> => {
      const path = joinPath(parentPath, name)
      await dockApi.fsCreate(requireWorkdir(), path, kind)
      await refreshAfterWrite(parentPath)
      return path
    },
    [refreshAfterWrite, requireWorkdir],
  )

  const renameEntry = useCallback(
    async (path: string, newName: string): Promise<string> => {
      const parent = parentDirOf(path)
      const toPath = joinPath(parent, newName)
      await dockApi.fsRename(requireWorkdir(), path, toPath)
      await refreshAfterWrite(parent)
      return toPath
    },
    [refreshAfterWrite, requireWorkdir],
  )

  const deleteEntry = useCallback(
    async (path: string): Promise<void> => {
      await dockApi.fsDelete(requireWorkdir(), path)
      await refreshAfterWrite(parentDirOf(path))
    },
    [refreshAfterWrite, requireWorkdir],
  )

  /** 拖拽移动：移入 toDir（ROOT_PATH = 根）。源/目标两个父目录都要刷新。 */
  const moveEntry = useCallback(
    async (path: string, toDir: string): Promise<string> => {
      const result = await dockApi.fsMove(requireWorkdir(), path, toDir === ROOT_PATH ? '' : toDir)
      await refreshAfterWrite(parentDirOf(path), toDir)
      return result.path
    },
    [refreshAfterWrite, requireWorkdir],
  )

  const openEntry = useCallback(async (path: string, mode: 'open' | 'reveal') => {
    await dockApi.fsOpenPath(requireWorkdir(), path, mode)
  }, [requireWorkdir])

  return {
    accessDenied,
    nodes,
    loadChildren,
    refreshVisible,
    searchQuery,
    setSearchQuery,
    searchResults,
    searchTruncated,
    searching,
    createEntry,
    renameEntry,
    deleteEntry,
    moveEntry,
    openEntry,
  }
}
