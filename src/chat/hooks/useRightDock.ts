import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from 'react'
import { environmentReadScope, environmentView, subscribeReadScope } from '../../api/environmentView'
import { isEmbeddedDock } from '../dock/useDockCapabilities'
import { peekSettings, subscribeSettings } from '../../api/settingsCache'
import { notifyError } from '../../components/appNoticeStore'
import { useT } from '../../components/i18n'
import type { AgentRuntimeConfig } from '../api'
import { dockApi } from '../dock/api'
import { deviceApi } from '../dock/deviceApi'
import { previewApi } from '../dock/previewApi'
import {
  onDockDiffPreviewRequest,
  onDockMarkdownPreviewRequest,
  onDockPreviewRequest,
  onDockSideAskRequest,
} from '../dock/dockPreview'
import { resolveDockPreviewTarget } from '../dock/dockPreviewTarget'
import type { DockOpenTabRequest, DockPreviewRequest, DockRevealRequest, DockTab } from '../dock/RightDock'
import type { DockSideAskRequest } from '../dock/SideAskPanel'
import {
  getRememberedDockOpen,
  getRememberedDockTab,
  getRememberedDockWidth,
  getRememberedTreeExpanded,
  rememberDockOpen,
  rememberDockTab,
  rememberDockWidth,
  rememberTreeExpanded,
} from '../persistence'
import { formatComposerFileMention } from '../slashCommands'
import { insertTextIntoComposer } from '../composerInsert'
import { useDockSubagent } from './useDockSubagent'
import { useTauriEvent } from './useTauriEvent'

export interface UseRightDockOptions {
  awaitingTarget?: boolean
  conversationId: string | null
  projectId: string | null
  /** 外部 agent 与内置 runtime 的实际写入目录不同，runtime 切换必须重解析 workdir。 */
  agentRuntimeKind: AgentRuntimeConfig['kind']
  worktreePath?: string | null
}

/**
 * 右侧 IDE dock 的页面级 owner：开合 / 宽度 / 页签 / 文件树展开态（均带 localStorage
 * 持久化）、跟随会话解析的 workdir，以及来自消息区工具卡片的预览 / 定位请求。
 * 工具卡片经 dockPreview 单监听信道到这里，再转成 RightDock 认得的请求对象。
 */
export function useRightDock({
  awaitingTarget = false,
  conversationId,
  projectId,
  agentRuntimeKind,
  worktreePath,
}: UseRightDockOptions) {
  const t = useT()
  const [open, setOpen] = useState(() => getRememberedDockOpen())
  const [width, setWidthState] = useState(() => getRememberedDockWidth())
  const [tab, setTabState] = useState<DockTab>(() => getRememberedDockTab())
  const [openTabRequest, setOpenTabRequest] = useState<DockOpenTabRequest | null>(null)
  const [workingRoot, setWorkingRoot] = useState(() =>
    peekSettings()?.chatTools.nativeTools.workingDirectory,
  )
  const [attempt, setAttempt] = useState(0)
  const retryDirectory = useCallback(() => setAttempt(value => value + 1), [])
  const [directory, setDirectory] = useState<{
    conversationId: string | null
    scope: string
    path: string
    failed: boolean
    attempt: number
  } | null>(null)
  const owner = environmentView()
  const session = useSyncExternalStore(subscribeReadScope, environmentReadScope)
  // A project draft always resolves to its host project root. Loading the
  // default directory later must not tear down that tree and its watcher.
  const projectDraft = projectId && !conversationId
  const scope = JSON.stringify([owner.environmentId, owner.revision, session, projectId,
    projectDraft ? null : agentRuntimeKind, projectDraft ? null : workingRoot])
  const currentDirectory = !awaitingTarget && directory?.scope === scope && directory.conversationId === conversationId && directory.attempt === attempt
  const workdir = worktreePath || (currentDirectory ? directory.path : '')
  // 同项目切换时可以保留标题栏的画面；文件树和操作仍等待当前对话的目录。
  const retainedWorkdir = !worktreePath && !currentDirectory && projectId && directory?.scope === scope ? directory.path : ''
  useEffect(() => subscribeSettings((settings) => {
    setWorkingRoot(settings.chatTools.nativeTools.workingDirectory)
  }), [])
  const [reveal, setReveal] = useState<DockRevealRequest>(null)
  const [preview, setPreview] = useState<DockPreviewRequest>(null)
  const [sideAsk, setSideAsk] = useState<DockSideAskRequest>(null)
  const sideAskNonceRef = useRef(0)
  const openRef = useRef(open)
  openRef.current = open
  const tabRef = useRef(tab)
  tabRef.current = tab
  /** RightDock 当前实际可见的面板；未挂载时为 undefined，避免关掉页签或切到启动页后与 tabRef 撕裂。 */
  const shownTabRef = useRef<DockTab | null | undefined>(undefined)
  const onShownTabChange = useCallback((shown: DockTab | null) => {
    shownTabRef.current = shown
  }, [])

  const treeKey = owner.environmentId && !owner.primaryLocal ? JSON.stringify([owner.environmentId, workdir]) : workdir
  // Tree paths are project data. Window width and tab preferences remain local.
  // Bind the first directory request to this root's expansion, not the paths
  // from the previous render (which may belong to a different device).
  const [expansion, setExpansion] = useState(() => ({ key: treeKey, paths: workdir ? getRememberedTreeExpanded(treeKey) : [] }))
  if (expansion.key !== treeKey) {
    setExpansion({ key: treeKey, paths: workdir ? getRememberedTreeExpanded(treeKey) : [] })
  }
  const treeExpanded = expansion.paths

  const showTab = useCallback((next: DockTab) => {
    setTabState(next)
    setOpenTabRequest({ tab: next })
    rememberDockTab(next)
    setOpen(true)
    rememberDockOpen(true)
  }, [])

  useEffect(() => deviceApi.subscribe(({ conversationId: changed, kind }) => {
    if (isEmbeddedDock() && kind === 'opened' && changed === conversationId) showTab('devices')
  }), [conversationId, showTab])

  useTauriEvent(previewApi.subscribe, ({ conversationId: changed, kind }) => {
    if (isEmbeddedDock() && kind === 'opened' && changed === conversationId) showTab('preview')
  }, [conversationId, showTab])

  // 按请求对象身份确认，避免旧请求的确认清除更新的请求。
  const onOpenTabRequestHandled = useCallback((request: DockOpenTabRequest) => {
    setOpenTabRequest((current) => current === request ? null : current)
  }, [])

  const onSideAskRequestHandled = useCallback((nonce: number) => {
    setSideAsk((current) => (current?.nonce === nonce ? null : current))
  }, [])

  const toggle = useCallback(() => {
    setOpenTabRequest(null)
    setOpen((prev) => {
      rememberDockOpen(!prev)
      return !prev
    })
  }, [])

  const close = useCallback(() => {
    setOpenTabRequest(null)
    setOpen(false)
    rememberDockOpen(false)
  }, [])

  /** 输入栏 Git 胶囊「在 Git 面板中打开」。 */
  const openGit = useCallback(() => showTab('git'), [showTab])
  /** 标题栏后台任务状态灯。 */
  const openTasks = useCallback(() => showTab('tasks'), [showTab])
  const subagent = useDockSubagent(conversationId, openTasks)

  const setWidth = useCallback((nextWidth: number) => {
    setWidthState(nextWidth)
    rememberDockWidth(nextWidth)
  }, [])

  const setTab = useCallback((next: DockTab) => {
    setOpenTabRequest(null)
    setTabState(next)
    rememberDockTab(next)
  }, [])

  const setTreeExpanded = useCallback((paths: string[]) => {
    setExpansion({ key: treeKey, paths })
    if (workdir) rememberTreeExpanded(treeKey, paths)
  }, [treeKey, workdir])

  /** Git 面板「在文件树中定位」：切到文件 tab 并展开定位。 */
  const revealInTree = useCallback((path: string) => {
    showTab('files')
    setReveal((prev) => ({ path, nonce: (prev?.nonce ?? 0) + 1 }))
  }, [showTab])

  // A click during a conversation switch must wait for that conversation's directory.
  useEffect(() => {
    let active = true
    let cwd = worktreePath ?? ''
    let resolving = !cwd
    let pending: (() => void) | undefined
    setPreview(null)
    setReveal(null)
    setSideAsk(null)
    if (awaitingTarget) return
    if (resolving) {
      void dockApi.resolveCwd(conversationId, projectId).catch(() => null).then((resolved) => {
        if (!active) return
        resolving = false
        cwd = resolved ?? ''
        setDirectory({ conversationId, scope, path: cwd, failed: resolved === null, attempt })
        pending?.()
      })
    } else {
      setDirectory(null)
    }
    const unsubscribe = onDockPreviewRequest((rawPath, link) => {
      if (link?.conversationId && link.conversationId !== conversationId) return false
      const openFile = () => {
        const target = resolveDockPreviewTarget(rawPath, cwd)
        if (!target) {
          notifyError(t.chatMsgOpenLinkFailed + rawPath)
          return
        }
        showTab('files')
        const path = target.revealRel
        if (path) setReveal((prev) => ({ path, nonce: (prev?.nonce ?? 0) + 1 }))
        setPreview((prev) => ({
          kind: 'file', ...target.request, line: link?.line,
          readOnly: !!link && path === null, nonce: (prev?.nonce ?? 0) + 1,
        }))
      }
      if (resolving) pending = openFile
      else openFile()
      return true
    })
    return () => { active = false; unsubscribe() }
  }, [awaitingTarget, conversationId, projectId, scope, worktreePath, attempt, showTab, t.chatMsgOpenLinkFailed])

  // 工具卡片点 +N -N 徽标或轮次更改卡点审查 → dock 侧栏渲染整份带色 diff。
  useEffect(() => onDockDiffPreviewRequest((payload) => {
    if (payload.conversationId && payload.conversationId !== conversationId) return
    showTab('files')
    setPreview((prev) => ({ kind: 'diff', ...payload, nonce: (prev?.nonce ?? 0) + 1 }))
  }), [conversationId, showTab])

  // claude 交计划（ExitPlanMode）→ dock 侧栏渲染整份计划。审批卡里那块 `max-h-40` 的
  // 灰框只够扫一眼，而「批不批这个计划」是要读完才能决定的。
  useEffect(() => onDockMarkdownPreviewRequest((payload) => {
    showTab('files')
    setPreview((prev) => ({ kind: 'markdown', ...payload, nonce: (prev?.nonce ?? 0) + 1 }))
  }), [showTab])

  // 消息区划词「旁路提问」或快捷键 Cmd/Ctrl+E → 打开右侧栏「旁路提问」页签。
  useEffect(() => onDockSideAskRequest((payload) => {
    const sideAskCurrentlyShown = shownTabRef.current !== undefined
      ? openRef.current && shownTabRef.current === 'side_ask'
      : openRef.current && tabRef.current === 'side_ask'
    if (payload.toggleIfActive && !payload.quote && sideAskCurrentlyShown) {
      close()
      return
    }
    showTab('side_ask')
    sideAskNonceRef.current += 1
    const nextNonce = sideAskNonceRef.current
    setSideAsk({
      quote: payload.quote,
      sourceMessageId: payload.sourceMessageId,
      nonce: nextNonce,
    })
  }), [close, showTab])

  /** 文件树「插入 @ 引用」：经 composerInsert 文本信道注入输入框正文。 */
  const insertMention = useCallback((path: string) => {
    insertTextIntoComposer(`${formatComposerFileMention(path)} `)
  }, [])

  return {
    open,
    width,
    tab,
    openTabRequest,
    showTab,
    onOpenTabRequestHandled,
    workdir,
    directoryStatus: workdir ? 'ready' as const : !currentDirectory ? 'locating' as const
      : directory.failed ? 'failed' as const : 'unassigned' as const,
    retryDirectory,
    workspaceWorkdir: workdir || retainedWorkdir,
    workspaceReadOnly: Boolean(retainedWorkdir),
    treeExpanded,
    reveal,
    preview,
    sideAsk,
    onSideAskRequestHandled,
    onShownTabChange,
    toggle,
    close,
    openGit,
    openTasks,
    subagent,
    setWidth,
    setTab,
    setTreeExpanded,
    revealInTree,
    insertMention,
  }
}
