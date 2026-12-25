import { DeviceGlyph } from '../components/DeviceGlyph'
import { FolderIcon as Folder } from '../components/FileIcon'
import { SidebarNavItem as NavRow } from '../components/SidebarNavItem'
import { notifyError } from '../components/appNoticeStore'
import { memo, useCallback, useEffect, useLayoutEffect, useImperativeHandle, useMemo, useRef, useState, useSyncExternalStore, type PointerEvent as ReactPointerEvent } from 'react'
import { createPortal } from 'react-dom'
import { save } from '../api/environmentDialog'
import { api } from '../api/tauri'
import { ChevronRight, ChevronsDownUp, ChevronsUpDown, CircleArrowUp, FolderPlus, Layers, MoreHorizontal, Plus, Settings, SquarePen } from 'lucide-react'
import type { ChatAssistant, ChatProject, ChatSet, ConversationListItem, ConversationSearchHit } from './types'
import { ComposeIcon, ExtensionsIcon, TasksIcon, SearchNavIcon } from '../settings/public/icons'
import { ConversationList, type SidebarWaitKind } from './ConversationList'
import { watchPendingDelegationParents } from './subagents/delegation'
import { useTauriEvent } from './hooks/useTauriEvent'
import type { ConversationRunMark } from './hooks/useConversationRunMarks'
import type { ConversationWaitKind } from './runInteractionInbox'
import { useScheduledTasks } from './scheduledTasks/useScheduledTasks'
import { ChatSectionMenu } from './ChatSectionMenu'
import { ProjectContextMenu } from './ProjectContextMenu'
import { ProjectDialog } from './ProjectDialog'
import { ProjectCreateDialog, type ProjectCreateRequest } from './ProjectCreateDialog'
import { CliImportDialog } from './CliImportDialog'
import { SetContextMenu } from './SetContextMenu'
import { SetDialog } from './SetDialog'
import { SidebarAccountMenu } from './SidebarAccountMenu'
import { getSettingsCached, peekSettingsSnapshot, subscribeSettings } from '../api/settingsCache'
import {
  getSidebarExtensionShortcutMeta,
  resolveSidebarExtensionShortcuts,
  type SidebarExtensionShortcutId,
} from '../settings/public/sidebarExtensions'
import { IconButton } from '../components/Button'
import { Select } from '../settings/public/controls'
import { getSharedAppUpdateStore } from '../settings/public/updates'
import { environmentReadScope, environmentView, subscribeEnvironmentView } from '../api/environmentView'
import { chatApi as standaloneApi, chatApiFor, type SidebarConversations } from './api'
import { applyIdOrder, moveIdToIndex } from '../utils/pointerReorder'
import { useInsertionReorder } from '../utils/insertionReorder'
import { withPinAt, type ConversationPin } from './conversationPins'
import {
  flattenForkGroups,
  orderForkedGroupConversations,
  orderForkedRecentConversations,
  type ForkConversationGroup,
} from './forkTree'
import { ChatTitlebarActions } from './ChatTitlebarActions'
import { chatTitlebarMacInsetClass, isMac, usesNativeTitlebar } from './platform'
import { clampSidebarWidth, SIDEBAR_DEFAULT_WIDTH, getRememberedRecentHidesProjects, getRememberedRecentHidesSets, getRememberedSidebarView, getRememberedSidebarTab, rememberRecentHidesProjects, rememberRecentHidesSets, rememberSidebarView, rememberSidebarTab } from './persistence'
import { useChatPerfRenderProbe } from './chatPerformanceProbe'
import type { ConversationMenuAnchor } from './ConversationContextMenu'
import type { ChatUserProfile } from './types'
import { useRemoteWebSession } from '../components/remoteWebSession'
import { UserAvatar } from './UserAvatar'
import { i18n, useT, type Lang } from '../components/i18n'
import { conversationMarkdownFilename } from './conversationExport'
import { displayConversationTitle, isPlaceholderTitle, isProvisionalTitle } from './conversationTitle'
import { setComposerConversationsLocal } from './composer/composerConversationsStore'
import { ProjectIcon } from './ProjectIcon'
import { ProjectEnvironmentBadge } from './devices/MultiMachineEnvironmentBadge'
import { useDeviceNotices } from './devices/deviceNotifications'
import { otherDeviceThreads, useSidebarDevices, useSidebarDisclosure } from './devices/useSidebarDevices'
import { DeviceGroups, type NavigateDevice } from './devices/SidebarDevices'
import { scopedEntityKey, setListScrolling } from '../environment-runtime/public/index'
import { getRouteConversationId } from './chatRoutes'
import { confirmDialog } from '../components/dialogQueue'
import type { BotEndpoint } from './bots/crossDeviceDelivery'
import { SidebarBotsSection } from './bots/SidebarBotsSection'
import { useBotsSnapshot } from './bots/botsStore'
import { ConversationSearchDialog } from './ConversationSearchDialog'

interface SidebarSessionSnapshot {
  conversations: ConversationListItem[]
  delegatedParents: SidebarConversations['delegatedParents']
  projects: ChatProject[]
  sets: ChatSet[]
  assistants: ChatAssistant[]
  conversationPins: Record<string, ConversationPin[]>
  rowsReady: boolean
  groupsReady: boolean
}

const MAX_SESSION_SIDEBAR_SNAPSHOTS = 8
const sessionSidebarSnapshots = new Map<number, SidebarSessionSnapshot>()

function updateSessionSidebarSnapshot(session: number, patch: Partial<SidebarSessionSnapshot>) {
  if (session <= 0) return
  const previous = sessionSidebarSnapshots.get(session) ?? {
    conversations: [],
    delegatedParents: {},
    projects: [],
    sets: [],
    assistants: [],
    conversationPins: {},
    rowsReady: false,
    groupsReady: false,
  }
  sessionSidebarSnapshots.delete(session)
  sessionSidebarSnapshots.set(session, { ...previous, ...patch })
  if (sessionSidebarSnapshots.size > MAX_SESSION_SIDEBAR_SNAPSHOTS) {
    sessionSidebarSnapshots.delete(sessionSidebarSnapshots.keys().next().value!)
  }
}

function resolveChatUserProfile(
  chat?: { userDisplayName?: string; userAvatar?: string } | null,
): ChatUserProfile {
  return {
    displayName: chat?.userDisplayName?.trim() || '',
    avatarUrl: chat?.userAvatar?.trim() || '',
  }
}

const modLabel = isMac ? '⌘' : 'Ctrl'

export type ExtensionsNavItem = import('./chatRoutes').ChatExtensionsNavItem

/**
 * 点击会话时要同步切换的侧栏导航上下文。
 *
 * 必须和会话选择合并成一次动作：若先调用 onSelectProject/onSelectSet，它们会先把路由
 * 写成空会话 #chat，hashchange 随后会取消正在加载的目标会话，最终停在新对话页。
 */
export interface ConversationSelectionScope {
  project: ChatProject | null
  set: ChatSet | null
}

const PROJECT_PREVIEW_LIMIT = 5

/** 滚动期间给容器挂 .is-scrolling（停止 1s 后摘除），配合 .kv-scrollbar-autohide
 *  实现"滚动时才出现"的滚动条。刻意不用 :hover 驱动——hover 的出现/消失时机不可预期。 */
function useScrollingFlag(ref: React.RefObject<HTMLElement | null>) {
  useEffect(() => {
    const el = ref.current
    if (!el) return
    let timer: number | undefined
    const onScroll = () => {
      el.classList.add('is-scrolling')
      window.clearTimeout(timer)
      timer = window.setTimeout(() => el.classList.remove('is-scrolling'), 1000)
    }
    el.addEventListener('scroll', onScroll, { passive: true })
    return () => {
      el.removeEventListener('scroll', onScroll)
      window.clearTimeout(timer)
      el.classList.remove('is-scrolling')
    }
  }, [ref])
}

function conversationProjectId(conversation: ConversationListItem): string | null {
  return conversation.project_id ?? conversation.projectId ?? null
}

function conversationBotId(conversation: ConversationListItem): string | null {
  return conversation.bot_id ?? conversation.botId ?? null
}

function conversationBelongsToProject(
  conversation: ConversationListItem,
  project: ChatProject,
): boolean {
  const projectId = conversationProjectId(conversation)
  return projectId ? projectId === project.id : conversation.folder === project.name
}

function findConversationProject(
  conversation: ConversationListItem,
  projects: ChatProject[],
): ChatProject | undefined {
  const projectId = conversationProjectId(conversation)
  if (projectId) return projects.find((project) => project.id === projectId)
  return projects.find((project) => conversation.folder === project.name)
}

/**
 * 生成中乐观行会盖住真实行。置顶和后台已生成的真实标题必须以真实列表为准，
 * 否则要等到 run 结束、乐观行卸掉才看得见。
 */
function overlayOptimisticConversation(
  optimistic: ConversationListItem,
  real: ConversationListItem | undefined,
): ConversationListItem {
  if (!real) return optimistic
  const nextPinned = Boolean(real.pinned)
  const pinChanged = nextPinned !== Boolean(optimistic.pinned)
  const realBotId = conversationBotId(real)
  const optBotId = conversationBotId(optimistic)
  const botChanged = Boolean(realBotId && realBotId !== optBotId)
  const optimisticStillAuto =
    isPlaceholderTitle(optimistic.title)
    || isProvisionalTitle(optimistic.title, optimistic.preview)
  const realHasGeneratedTitle =
    Boolean(real.title?.trim())
    && !isPlaceholderTitle(real.title)
    && !isProvisionalTitle(real.title, real.preview)
  const titleChanged = optimisticStillAuto && realHasGeneratedTitle && real.title !== optimistic.title
  if (!pinChanged && !titleChanged && !botChanged) return optimistic
  return {
    ...optimistic,
    pinned: nextPinned,
    ...(titleChanged ? { title: real.title } : {}),
    ...(botChanged ? { bot_id: realBotId, botId: realBotId } : {}),
  }
}

function applyPinOverrides(
  items: ConversationListItem[],
  overrides: Record<string, boolean>,
): ConversationListItem[] {
  if (Object.keys(overrides).length === 0) return items
  return items.map((item) => {
    const pinned = overrides[item.id]
    if (pinned === undefined || Boolean(item.pinned) === pinned) return item
    return { ...item, pinned }
  })
}

export interface SidebarProps {
  lang: Lang
  ownerEnvironmentId?: string
  transitionConversationId?: string
  currentConversationId?: string
  generatingConversationIds?: ReadonlySet<string>
  waitingConversations?: ReadonlyMap<string, ConversationWaitKind>
  conversationRunMarks?: ReadonlyMap<string, ConversationRunMark>
  optimisticConversations?: ConversationListItem[]
  /**
   * 当前打开的对话。后端 list 排除归档，所以归档后仍开着的对话不会出现在
   * `conversations` 里；生成中的乐观行能看见它，结束后就被剪掉。
   */
  openConversation?: ConversationListItem | null
  selectedProject?: ChatProject | null
  createProjectRef?: React.Ref<() => void>
  onSelectProject: (project: ChatProject | null) => void
  selectedSet?: ChatSet | null
  onSelectSet: (set: ChatSet | null) => void
  onSelectConversation: (
    id: string,
    conversation?: ConversationSearchHit | ConversationListItem,
    scope?: ConversationSelectionScope,
  ) => void
  onOpenDevices?: (initialBot?: BotEndpoint, inbox?: boolean) => void
  onNavigateDevice?: NavigateDevice
  onNewConversation: () => void
  onOpenInPopout?: (conversationId: string) => void | Promise<void>
  onConversationDeleted?: (id: string) => void
  onForceDropConversation?: (id: string) => void
  /** 真实会话列表 refetch 落地后回调（父组件据此对账运行态并剪枝乐观条目，见 visibleConversations 注释）。 */
  onConversationsLoaded?: (catalog?: SidebarConversations) => void
  onOpenSettings: (tab?: 'about' | 'sessions') => void
  onOpenExtensionsItem: (item: ExtensionsNavItem) => void
  onSelectLang: (lang: Lang) => void
  onOpenUsage: () => void
  settingsActive?: boolean
  extensionsActive?: ExtensionsNavItem | null
  collapsed: boolean
  onToggleCollapsed: () => void
  /** 展开态宽度。拖拽过程只写 CSS 变量，松手才回传。 */
  width?: number
  onWidthChange?: (width: number) => void
  refreshKey: number
  profileRefreshKey?: number
  searchOpen: boolean
  onSearchOpenChange: (open: boolean) => void
}

function SidebarUserFooter({
  profile,
  lang,
  settingsActive,
  onOpenSettings,
  onSelectLang,
  onOpenUsage,
}: {
  profile: ChatUserProfile
  lang: Lang
  settingsActive: boolean
  onOpenSettings: (tab?: 'about') => void
  onSelectLang: (lang: Lang) => void
  onOpenUsage: () => void
}) {
  const [menuRect, setMenuRect] = useState<{ left: number; top: number; width: number } | null>(null)
  const rowRef = useRef<HTMLDivElement>(null)
  const t = i18n[lang]

  const webSession = useRemoteWebSession(lang)
  const updateStore = getSharedAppUpdateStore()
  const updateSnapshot = useSyncExternalStore(
    updateStore.subscribe,
    updateStore.getSnapshot,
    updateStore.getSnapshot,
  )
  const updateAvailable =
    (updateSnapshot.status === 'available' && Boolean(updateSnapshot.info?.available) && !updateSnapshot.info?.checkFailed)
    || updateSnapshot.downloadState === 'downloading'
    || updateSnapshot.downloadState === 'downloaded'
    || updateSnapshot.downloadState === 'installing'

  useEffect(() => {
    let cancelled = false
    void (async () => {
      try {
        const settings = await getSettingsCached()
        if (cancelled) return
        updateStore.syncAutoCheck(settings.autoCheckUpdate !== false)
      } catch {
        // An unavailable check must not advertise a new version.
      }
    })()
    return () => { cancelled = true }
  }, [updateStore])

  const toggleMenu = () => {
    if (menuRect) {
      setMenuRect(null)
      return
    }
    const rect = rowRef.current?.getBoundingClientRect()
    if (!rect) return
    setMenuRect({ left: rect.left, top: rect.top, width: rect.width })
  }

  return (
    <div
      className="chat-sidebar-footer shrink-0 border-t border-neutral-200/60 p-1.5"
      data-tauri-drag-region="false"
    >
      <div
        ref={rowRef}
        className={`flex w-full items-center gap-1 rounded-lg px-1.5 py-1 transition-colors ${
          menuRect || settingsActive
            ? 'bg-neutral-900/[0.06]'
            : 'hover:bg-neutral-900/[0.04]'
        }`}
      >
        <button
          type="button"
          onClick={toggleMenu}
          className="flex min-w-0 flex-1 items-center gap-2 text-left"
          aria-haspopup="menu"
          aria-expanded={menuRect !== null}
        >
          <span className="relative flex shrink-0" title={webSession?.label}>
            <UserAvatar profile={profile} size={22} />
            {webSession && (
              <span className="remote-session-dot" data-status={webSession.status} role="status">
                <span className="sr-only">{webSession.label}</span>
              </span>
            )}
          </span>
          <span
            className="min-w-0 flex-1 truncate text-[12px] text-neutral-700"
            title={profile.displayName || undefined}
          >
            {profile.displayName || 'Kivio'}
          </span>
        </button>
        {updateAvailable && (
          <IconButton
            size="xs"
            label={lang === 'zh' ? '发现新版本' : 'Update available'}
            onClick={() => {
              setMenuRect(null)
              if (!settingsActive && (updateSnapshot.cardCollapsed || updateSnapshot.cardDismissedForSession)) {
                updateStore.revealCard()
                return
              }
              onOpenSettings('about')
            }}
          >
            <CircleArrowUp strokeWidth={1.75} color="var(--accent)" />
          </IconButton>
        )}
        <IconButton
          size="xs"
          label={`${t.settings} (${isMac ? '⌘,' : 'Ctrl+,'})`}
          onClick={() => {
            setMenuRect(null)
            onOpenSettings()
          }}
        >
          <Settings strokeWidth={1.75} />
        </IconButton>
      </div>

      {menuRect && (
        <SidebarAccountMenu
          triggerRect={menuRect}
          lang={lang}
          onSelectLang={onSelectLang}
          onOpenUsage={onOpenUsage}
          onClose={() => setMenuRect(null)}
        />
      )}
    </div>
  )
}

/** 设置页侧栏底部的账号行：与聊天侧栏同一组件，自己读头像资料。 */
export function SettingsNavFooter({ lang, onOpenSettings, onSelectLang, onOpenUsage }: {
  lang: Lang
  onOpenSettings: (tab?: 'about') => void
  onSelectLang: (lang: Lang) => void
  onOpenUsage: () => void
}) {
  const [profile, setProfile] = useState(() => resolveChatUserProfile(peekSettingsSnapshot()?.settings.chat))
  useEffect(() => {
    let cancelled = false
    void getSettingsCached().then((settings) => {
      if (!cancelled) setProfile(resolveChatUserProfile(settings.chat))
    }).catch((err) => console.error('Failed to load chat user profile:', err))
    return () => { cancelled = true }
  }, [])
  return (
    <SidebarUserFooter
      profile={profile}
      lang={lang}
      settingsActive
      onOpenSettings={onOpenSettings}
      onSelectLang={onSelectLang}
      onOpenUsage={onOpenUsage}
    />
  )
}


function ExtensionsNav({
  shortcuts,
  activeItem,
  onSelectItem,
}: {
  shortcuts: readonly SidebarExtensionShortcutId[]
  activeItem?: ExtensionsNavItem | null
  onSelectItem: (item: ExtensionsNavItem) => void
}) {
  const t = useT()
  const items = useMemo(
    () => shortcuts
      .map((id) => getSidebarExtensionShortcutMeta(id))
      .filter((item): item is NonNullable<typeof item> => Boolean(item)),
    [shortcuts],
  )
  const effectiveActiveItem = items.some((item) => item.id === activeItem)
    ? activeItem
    : (activeItem === 'skill' || activeItem === 'mcp') && items.some((item) => item.id === 'plugins')
      ? 'plugins'
      : null
  const [expanded, setExpanded] = useState(() => Boolean(effectiveActiveItem))

  useEffect(() => {
    if (effectiveActiveItem) setExpanded(true)
  }, [effectiveActiveItem])

  if (items.length === 0) return null

  const highlighted = expanded || !!effectiveActiveItem

  return (
    <div className="py-0.5">
      <button
        type="button"
        onClick={() => setExpanded((open) => !open)}
        className={`kv-nav-motion group flex w-full items-center gap-2.5 rounded-lg px-3 py-1.5 text-left text-[13px] font-medium transition-colors ${
          highlighted
            ? 'bg-neutral-900/[0.06] text-neutral-900'
            : 'text-neutral-800 hover:bg-neutral-900/[0.04]'
        }`}
        aria-expanded={expanded}
      >
        <span className="flex h-5 w-5 shrink-0 items-center justify-center text-neutral-600 transition-colors group-hover:text-neutral-800">
          <ExtensionsIcon size={18} strokeWidth={1.75} />
        </span>
        <span className="min-w-0 flex-1 truncate">{t.chatNavExtensions}</span>
        <ChevronRight
          size={14}
          strokeWidth={2}
          className={`shrink-0 text-neutral-400 transition-transform ease-kv-standard dark:text-neutral-500 ${
            expanded ? 'rotate-90' : ''
          }`}
        />
      </button>
      {expanded && (
        <div className="ml-[12px] mt-0.5 grid grid-cols-2 gap-x-1">
          {items.map((item) => {
            const active = effectiveActiveItem === item.id
            const Icon = item.icon
            return (
              <button
                key={item.id}
                type="button"
                onClick={() => onSelectItem(item.id)}
                className={`kv-nav-motion flex items-center gap-2 rounded-md py-1.5 pl-2 pr-1 text-left text-[13px] transition-colors ${
                  active
                    ? 'font-medium text-neutral-900'
                    : 'text-neutral-700 hover:bg-neutral-900/[0.04] hover:text-neutral-900'
                }`}
              >
                <span className={`flex h-4 w-4 shrink-0 items-center justify-center ${
                  active ? 'text-neutral-700' : 'text-neutral-400 dark:text-neutral-500'
                }`}>
                  <Icon size={15} strokeWidth={1.75} />
                </span>
                <span className="min-w-0 flex-1 truncate">{item.label(t)}</span>
              </button>
            )
          })}
        </div>
      )}
    </div>
  )
}

function applySidebarWidthCss(aside: HTMLElement | null, nextWidth: number) {
  const px = `${nextWidth}px`
  aside?.style.setProperty('--chat-sidebar-width', px)
  const shell = aside?.closest('.chat-window-shell')
  if (shell instanceof HTMLElement) {
    shell.style.setProperty('--chat-sidebar-width', px)
  }
}

function setSidebarResizing(aside: HTMLElement | null, resizing: boolean) {
  const shell = aside?.closest('.chat-window-shell')
  if (shell instanceof HTMLElement) {
    shell.classList.toggle('is-sidebar-resizing', resizing)
  }
}

function initialFlatScope(flatView: boolean) {
  if (!flatView || !location.hash.startsWith('#chat?')) return 'all'
  const params = new URLSearchParams(location.hash.slice(6))
  for (const kind of ['project', 'set']) {
    const id = params.get(kind)
    if (id) return kind + ':' + id
  }
  return 'all'
}

export const Sidebar = memo(function Sidebar({
  lang,
  ownerEnvironmentId,
  transitionConversationId,
  currentConversationId,
  generatingConversationIds = new Set(),
  waitingConversations: interactionWaits,
  conversationRunMarks,
  optimisticConversations = [],
  openConversation = null,
  selectedProject = null,
  createProjectRef,
  onSelectProject,
  selectedSet = null,
  onSelectSet,
  onSelectConversation,
  onNewConversation,
  onOpenDevices,
  onNavigateDevice,
  onOpenInPopout,
  onConversationDeleted,
  onForceDropConversation,
  onConversationsLoaded,
  onOpenSettings,
  onOpenExtensionsItem,
  onSelectLang,
  onOpenUsage,
  settingsActive = false,
  extensionsActive = null,
  collapsed,
  onToggleCollapsed,
  width = SIDEBAR_DEFAULT_WIDTH,
  onWidthChange,
  refreshKey,
  profileRefreshKey = 0,
  searchOpen,
  onSearchOpenChange,
}: SidebarProps) {
  const t = i18n[lang]
  const asideRef = useRef<HTMLElement>(null)
  const dragStateRef = useRef<{ startX: number; startWidth: number; width: number; raf: number } | null>(null)
  // 折叠后侧栏仍挂载（用于滑出动画），用 inert 让其退出 tab 序 / 不可点击 / 不进 a11y 树。
  // useLayoutEffect：在绘制前与 JSX 里的 aria-hidden 原子地一起生效，避免短暂可聚焦窗口。
  useLayoutEffect(() => {
    const el = asideRef.current
    if (el) el.inert = collapsed
  }, [collapsed])
  useLayoutEffect(() => {
    applySidebarWidthCss(asideRef.current, width)
  }, [width])
  const stopResizeRef = useRef<(() => void) | null>(null)
  useEffect(() => () => {
    stopResizeRef.current?.()
  }, [])
  const handleResizeStart = useCallback(
    (event: ReactPointerEvent<HTMLDivElement>) => {
      if (event.button !== 0) return
      event.preventDefault()
      event.stopPropagation()
      stopResizeRef.current?.()
      const aside = asideRef.current
      const measured = aside?.getBoundingClientRect().width ?? 0
      const startWidth = measured > 0 ? measured : width
      dragStateRef.current = { startX: event.clientX, startWidth, width: startWidth, raf: 0 }
      setSidebarResizing(aside, true)

      const onMove = (moveEvent: PointerEvent) => {
        const state = dragStateRef.current
        if (!state) return
        const nextWidth = clampSidebarWidth(state.startWidth + (moveEvent.clientX - state.startX), window.innerWidth)
        state.width = nextWidth
        if (!state.raf) {
          state.raf = window.requestAnimationFrame(() => {
            state.raf = 0
            applySidebarWidthCss(asideRef.current, state.width)
          })
        }
      }
      const cleanup = (commit: boolean) => {
        window.removeEventListener('pointermove', onMove)
        window.removeEventListener('pointerup', onUp)
        window.removeEventListener('pointercancel', onCancel)
        window.removeEventListener('blur', onCancel)
        stopResizeRef.current = null
        const state = dragStateRef.current
        dragStateRef.current = null
        setSidebarResizing(asideRef.current ?? aside, false)
        if (!state) return
        if (state.raf) window.cancelAnimationFrame(state.raf)
        if (commit) {
          applySidebarWidthCss(asideRef.current, state.width)
          if (state.width !== Math.round(startWidth)) onWidthChange?.(state.width)
        }
      }
      const onUp = () => cleanup(true)
      const onCancel = () => cleanup(true)
      stopResizeRef.current = () => cleanup(false)
      window.addEventListener('pointermove', onMove)
      window.addEventListener('pointerup', onUp)
      window.addEventListener('pointercancel', onCancel)
      window.addEventListener('blur', onCancel)
    },
    [onWidthChange, width],
  )
  const [conversations, setConversations] = useState<ConversationListItem[]>([])
  const [delegatedParents, setDelegatedParents] = useState<SidebarConversations['delegatedParents']>({})
  const [pendingParents, setPendingParents] = useState<string[]>([])
  const [hasAuthoritativeCatalogRuns, setHasAuthoritativeCatalogRuns] = useState(false)
  const view = useSyncExternalStore(subscribeEnvironmentView, environmentView)
  const propsMatchView = !ownerEnvironmentId || !view.environmentId || ownerEnvironmentId === view.environmentId
  const activeCurrentConversationId = transitionConversationId ?? (propsMatchView ? currentConversationId : undefined)
  const activeOpenConversation = propsMatchView
    && (!openConversation || !(openConversation.environmentId ?? openConversation.environment_id) || !view.environmentId
      || (openConversation.environmentId ?? openConversation.environment_id) === view.environmentId)
    ? openConversation
    : null
  const activeOptimisticConversations = useMemo(
    () => (propsMatchView
      ? optimisticConversations.filter((item) => {
          const itemOwner = item.environmentId ?? item.environment_id
          return !itemOwner || !view.environmentId || itemOwner === view.environmentId
        })
      : []),
    [optimisticConversations, propsMatchView, view.environmentId],
  )
  const activeSelectedProject = propsMatchView ? selectedProject : null
  const activeSelectedSet = propsMatchView ? selectedSet : null
  const { unread: unreadNotices } = useDeviceNotices()
  const directory = useSidebarDevices(!!onNavigateDevice)
  const activeDevice = directory.catalog.find(host => host.environmentId === directory.owner)
  useTauriEvent(watchPendingDelegationParents, parents => {
    setPendingParents(previous => previous.length === parents.length && previous.every((id, i) => id === parents[i])
      ? previous : parents)
  }, [view])
  const effectiveGeneratingConversationIds = useMemo(() => {
    if (hasAuthoritativeCatalogRuns || view.primaryLocal || !activeDevice?.ready || !activeDevice.snapshot) {
      return generatingConversationIds
    }
    let merged: Set<string> | null = null
    for (const thread of activeDevice.snapshot.threads) {
      if (thread.status === 'running' && !generatingConversationIds.has(thread.id)) {
        merged ??= new Set(generatingConversationIds)
        merged.add(thread.id)
      }
    }
    return merged ?? generatingConversationIds
  }, [activeDevice, generatingConversationIds, hasAuthoritativeCatalogRuns, view.primaryLocal])
  const waitingConversations = useMemo(() => {
    const shellThreads = !hasAuthoritativeCatalogRuns && !view.primaryLocal && activeDevice?.ready
      ? activeDevice.snapshot?.threads
      : undefined
    const hasShellWaits = Boolean(shellThreads?.some(thread => thread.waitKind))
    if (!pendingParents.length && !hasShellWaits) return interactionWaits
    const waits = new Map<string, SidebarWaitKind>(interactionWaits)
    if (shellThreads) {
      for (const thread of shellThreads) {
        if (thread.waitKind && !waits.has(thread.id)) waits.set(thread.id, thread.waitKind)
      }
    }
    for (const id of pendingParents) {
      const rowId = delegatedParents[id]?.id ?? id
      if (!waits.has(rowId) && !effectiveGeneratingConversationIds.has(rowId)) waits.set(rowId, 'delegation')
    }
    return waits
  }, [activeDevice, delegatedParents, effectiveGeneratingConversationIds, hasAuthoritativeCatalogRuns, interactionWaits, pendingParents, view.primaryLocal])
  const { tasks: scheduledTasks } = useScheduledTasks()
  const chatApi = useMemo(() => view.environmentId ? chatApiFor(view) : standaloneApi, [view])
  const { bots } = useBotsSnapshot()
  const botHomeIds = useMemo(
    () => new Set(bots.map((b) => b.homeConversationId).filter((id): id is string => Boolean(id))),
    [bots],
  )
  const isBotConversation = useCallback(
    (conv: ConversationListItem): boolean =>
      Boolean(conversationBotId(conv) || botHomeIds.has(conv.id)),
    [botHomeIds],
  )
  const scheduledTaskNamesByConversation = useMemo(() => {
    const names = new Map<string, string[]>()
    for (const task of scheduledTasks ?? []) {
      const id = task.conversationId
      if (!task.enabled || task.status !== 'active') continue
      const existing = names.get(id)
      if (existing) existing.push(task.name)
      else names.set(id, [task.name])
    }
    return names
  }, [scheduledTasks])
  const [projects, setProjects] = useState<ChatProject[]>([])
  const [sets, setSets] = useState<ChatSet[]>([])
  // 集/项目里对话的钉住位置：group_id → 钉子表。底座仍是时间序，见 conversationPins.ts。
  const pinScope = useRef<number | null>(null)
  const rowScope = useRef<number | null>(null)
  const [conversationPins, setConversationPins] = useState<Record<string, ConversationPin[]>>({})
  // 置顶手势的进行中覆盖：生成中乐观行 / 列表 refetch 都不得把刚点的 PIN 冲掉。
  const [pinOverrides, setPinOverrides] = useState<Record<string, boolean>>({})
  /** 归档已乐观摘掉、但 persist/refetch 尚未落地：挡住过期 list 把条目写回来（其余行会跟着上下抽）。 */
  const [suppressedConversationIds, setSuppressedConversationIds] = useState<ReadonlySet<string>>(
    () => new Set(),
  )
  const [titleGeneratingIds, setTitleGeneratingIds] = useState<Set<string>>(() => new Set())
  const [assistants, setAssistants] = useState<ChatAssistant[]>([])
  // 侧栏三块改为横排标签页：同一时刻只显示一块（对话/集/项目）。
  const [activeTab, setActiveTab] = useState(getRememberedSidebarTab)
  const [sidebarView, setSidebarView] = useState(getRememberedSidebarView)
  const flatView = sidebarView === 'flat'
  const [flatScope, setFlatScope] = useState(() => initialFlatScope(flatView))
  const toggleSidebarView = () => {
    const next = flatView ? 'classic' : 'flat'
    setSidebarView(next)
    rememberSidebarView(next)
  }
  const [recentHidesProjects, setRecentHidesProjects] = useState(getRememberedRecentHidesProjects)
  const toggleRecentHidesProjects = () => {
    const next = !recentHidesProjects
    setRecentHidesProjects(next)
    rememberRecentHidesProjects(next)
  }
  const [recentHidesSets, setRecentHidesSets] = useState(getRememberedRecentHidesSets)
  const toggleRecentHidesSets = () => {
    const next = !recentHidesSets
    setRecentHidesSets(next)
    rememberRecentHidesSets(next)
  }

  const [collapsedGroups, setCollapsedGroups] = useSidebarDisclosure('collapsed')
  const [expandedLists, setExpandedLists] = useSidebarDisclosure('expandedLists')
  const [rowsReady, setRowsReady] = useState(false)
  const [groupsReady, setGroupsReady] = useState(false)
  const [loading, setLoading] = useState(true)
  const [everReady, setEverReady] = useState(false)
  const [sectionMenuAnchor, setSectionMenuAnchor] = useState<ConversationMenuAnchor | null>(null)
  const [projectMenuState, setProjectMenuState] = useState<{
    projectId: string
    anchor: ConversationMenuAnchor
  } | null>(null)
  const [dialogProject, setDialogProject] = useState<ChatProject | null | undefined>(undefined)
  const [importProject, setImportProject] = useState<ChatProject | null>(null)
  const [projectSaving, setProjectSaving] = useState(false)
  const [projectError, setProjectError] = useState('')
  const [setMenuState, setSetMenuState] = useState<{
    setId: string
    anchor: ConversationMenuAnchor
  } | null>(null)
  const [dialogSet, setDialogSet] = useState<ChatSet | null | undefined>(undefined)
  const [setDialogSaving, setSetDialogSaving] = useState(false)
  const [setDialogError, setSetDialogError] = useState('')
  // Forget unscoped lists before rendering a different editor's summaries.
  // The window's tab, collapsed groups, scroll container and bot rows stay mounted.
  const [source, setSource] = useState(view)
  if (source !== view) {
    const nextSession = environmentReadScope()
    const warm = nextSession > 0 ? sessionSidebarSnapshots.get(nextSession) : undefined
    setSource(view)
    setConversations(warm?.conversations ?? [])
    setDelegatedParents(warm?.delegatedParents ?? {})
    setPendingParents([])
    setHasAuthoritativeCatalogRuns(false)
    setProjects(warm?.projects ?? [])
    setSets(warm?.sets ?? [])
    setAssistants(warm?.assistants ?? [])
    setConversationPins(warm?.conversationPins ?? {})
    setPinOverrides({})
    setSuppressedConversationIds(new Set())
    setTitleGeneratingIds(new Set())
    setProjectMenuState(null)
    setSetMenuState(null)
    setDialogProject(undefined)
    setDialogSet(undefined)
    setImportProject(null)
    setProjectError('')
    setSetDialogError('')
    setProjectSaving(false)
    setSetDialogSaving(false)
    setSectionMenuAnchor(null)
    setFlatScope(initialFlatScope(flatView))
    setRowsReady(warm?.rowsReady ?? false)
    setGroupsReady(warm?.groupsReady ?? false)
    setLoading(!(warm?.rowsReady || warm?.groupsReady))
  }
  const sectionMenuButtonRef = useRef<HTMLButtonElement>(null)
  const [userProfile, setUserProfile] = useState(() => resolveChatUserProfile())
  const [extensionShortcuts, setExtensionShortcuts] = useState<SidebarExtensionShortcutId[]>(() =>
    resolveSidebarExtensionShortcuts(peekSettingsSnapshot?.()?.settings.sidebarExtensionShortcuts),
  )
  useChatPerfRenderProbe('Sidebar', {
    collapsed,
    settingsActive,
    activeTab,
    conversations: conversations.length,
  })

  useEffect(() => {
    let cancelled = false
    const syncShortcuts = (raw?: readonly string[] | null) => {
      const next = resolveSidebarExtensionShortcuts(raw)
      setExtensionShortcuts((prev) => (
        prev.length === next.length && prev.every((id, idx) => id === next[idx]) ? prev : next
      ))
    }
    const unsubscribe = subscribeSettings?.((settings) => {
      if (cancelled) return
      setUserProfile(resolveChatUserProfile(settings.chat))
      syncShortcuts(settings.sidebarExtensionShortcuts)
    })
    void getSettingsCached().then((settings) => {
      if (cancelled) return
      setUserProfile(resolveChatUserProfile(settings.chat))
      syncShortcuts(settings.sidebarExtensionShortcuts)
    }).catch((err) => {
      console.error('Failed to load chat user profile:', err)
    })
    return () => {
      cancelled = true
      unsubscribe?.()
    }
  }, [profileRefreshKey])

  // Selection/callbacks are navigation state, not catalog invalidations. Read the
  // latest committed props when a request finishes without restarting it.
  const sidebarInputsRef = useRef({
    propsMatchView,
    selectedProject: activeSelectedProject,
    selectedSet: activeSelectedSet,
    onSelectProject,
    onSelectSet,
    onConversationsLoaded,
  })
  useLayoutEffect(() => {
    sidebarInputsRef.current = {
      propsMatchView,
      selectedProject: activeSelectedProject,
      selectedSet: activeSelectedSet,
      onSelectProject,
      onSelectSet,
      onConversationsLoaded,
    }
  })
  type LoadOptions = { silent?: boolean; rowsOnly?: boolean }
  const rowRefreshTimer = useRef<ReturnType<typeof setTimeout>>()
  const haveGroups = useRef(false)
  const sidebarRequestRef = useRef<{ promise: Promise<void>; queued?: LoadOptions } | null>(null)
  const sidebarMountedRef = useRef(false)
  useLayoutEffect(() => {
    sidebarMountedRef.current = true
    return () => {
      sidebarMountedRef.current = false
      clearTimeout(rowRefreshTimer.current)
      rowRefreshTimer.current = undefined
      haveGroups.current = false
      sidebarRequestRef.current = null
    }
  }, [view])

  const loadSidebarData = useCallback((options: LoadOptions = {}): Promise<void> => {
    if (!sidebarMountedRef.current || view !== environmentView()) return Promise.resolve()
    clearTimeout(rowRefreshTimer.current)
    rowRefreshTimer.current = undefined
    const pending = sidebarRequestRef.current
    if (pending) {
      // Mutations arriving during a read need one fresh snapshot afterwards,
      // not an unbounded number of concurrent IPC requests.
      // A row event must not downgrade a queued full refresh.
      if (!pending.queued || !options.rowsOnly) pending.queued = options
      return pending.promise
    }
    const request: { promise: Promise<void>; queued?: LoadOptions } = { promise: Promise.resolve() }
    sidebarRequestRef.current = request
    const isCurrent = () => sidebarRequestRef.current === request && sidebarMountedRef.current && view === environmentView()
    request.promise = (async () => {
      let next: LoadOptions | undefined = options
      while (next && isCurrent()) {
        const silent = next.silent ?? false
        const session = environmentReadScope()
        const rowsOnly = next.rowsOnly && haveGroups.current
        request.queued = undefined
        if (!silent) setLoading(true)
        try {
          const results = await Promise.allSettled([
            chatApi.getSidebarConversations().then(catalog => {
              if (!isCurrent() || (request.queued && !request.queued.rowsOnly)) return
              rowScope.current = session
              setRowsReady(true)
              setConversations(catalog.conversations)
              setComposerConversationsLocal(catalog.conversations)
              setDelegatedParents(catalog.delegatedParents)
              updateSessionSidebarSnapshot(session, {
                conversations: catalog.conversations,
                delegatedParents: catalog.delegatedParents,
                rowsReady: true,
              })
              if (Array.isArray(catalog.runningConversationIds)) {
                setHasAuthoritativeCatalogRuns(true)
              }
              // Show progress even when events arrive faster than the round trip.
              // Only the final read can retire items created during an earlier one.
              if (!request.queued) sidebarInputsRef.current.onConversationsLoaded?.(catalog)
              setLoading(false)
            }),
            rowsOnly ? undefined : chatApi.getAssistants().then(value => {
              if (isCurrent() && (!request.queued || request.queued.rowsOnly)) {
                setAssistants(value)
                updateSessionSidebarSnapshot(session, { assistants: value })
              }
            }),
            rowsOnly ? undefined : Promise.allSettled([
              chatApi.getProjects(), chatApi.getSets(), chatApi.getConversationPins(),
            ]).then(([projectResult, setResult, pinResult]) => {
              if (!isCurrent() || (request.queued && !request.queued.rowsOnly)) return
              // A failed read must not release the batch while its siblings
              // are still running, or retries can pile up behind them.
              if (projectResult.status === 'rejected') throw projectResult.reason
              if (setResult.status === 'rejected') throw setResult.reason
              if (pinResult.status === 'rejected') throw pinResult.reason
              haveGroups.current = true
              setGroupsReady(true)
              setProjects(projectResult.value)
              setSets(setResult.value)
              pinScope.current = session
              setConversationPins(pinResult.value)
              updateSessionSidebarSnapshot(session, {
                projects: projectResult.value,
                sets: setResult.value,
                conversationPins: pinResult.value,
                groupsReady: true,
              })
              // A late response must never clear the group the user has since
              // selected using a closure from a previous navigation, nor wipe an
              // open/transitioning conversation route.
              const inputs = sidebarInputsRef.current
              if (inputs.propsMatchView && !getRouteConversationId()) {
                const selectedProjectOwner = inputs.selectedProject?.environment_id ?? inputs.selectedProject?.environmentId
                if (
                  inputs.selectedProject
                  && (!selectedProjectOwner || !view.environmentId || selectedProjectOwner === view.environmentId)
                  && !projectResult.value.some(project => project.id === inputs.selectedProject?.id)
                ) {
                  inputs.onSelectProject(null)
                }
                const selectedSetOwner = inputs.selectedSet?.environmentId
                if (
                  inputs.selectedSet
                  && (!selectedSetOwner || !view.environmentId || selectedSetOwner === view.environmentId)
                  && !setResult.value.some(set => set.id === inputs.selectedSet?.id)
                ) {
                  inputs.onSelectSet(null)
                }
              }
            }),
          ])
          for (const result of results) if (result.status === 'rejected') throw result.reason
        } catch (err) {
          if (isCurrent() && !request.queued) {
            console.error('Failed to load chat sidebar data:', err)
            notifyError(`${t.chatSidebarLoadFailed}\n${err instanceof Error ? err.message : String(err)}`)
          }
        } finally {
          if (isCurrent()) setLoading(false)
        }
        next = request.queued
      }
    })().finally(() => {
      if (sidebarRequestRef.current === request) sidebarRequestRef.current = null
    })
    return request.promise
  }, [chatApi, t.chatSidebarLoadFailed, view])

  // Keep bursts of remote run/title events local to the sidebar. A fixed
  // window coalesces them without postponing updates during a long run.
  useTauriEvent(api.onChatConversationsChanged, scope => {
    if (scope !== 'rows') {
      void loadSidebarData({ silent: true })
    } else if (rowRefreshTimer.current === undefined) {
      rowRefreshTimer.current = setTimeout(() => {
        void loadSidebarData({ silent: true, rowsOnly: true })
      }, 80)
    }
  }, [loadSidebarData])

  useEffect(() => {
    // Initial state already shows the skeleton. Subsequent invalidations keep
    // the current rows visible, including after a StrictMode effect restart.
    void loadSidebarData({ silent: true })
  }, [loadSidebarData, refreshKey])

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (settingsActive) return
      const mod = e.metaKey || e.ctrlKey
      if (!mod || e.key.toLowerCase() !== 'p') return
      e.preventDefault()
      openCreateProjectDialog()
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [settingsActive])

  const handleRenameConversation = async (id: string, title: string) => {
    try {
      await chatApi.updateConversation(id, { title })
      await loadSidebarData({ silent: true })
    } catch (err) {
      console.error('Failed to rename conversation:', err)
      void notifyError(err instanceof Error ? err.message : String(err))
    }
  }

  const handleRegenerateConversationTitle = async (id: string) => {
    setTitleGeneratingIds((previous) => {
      if (previous.has(id)) return previous
      const next = new Set(previous)
      next.add(id)
      return next
    })
    try {
      const updated = await chatApi.regenerateConversationTitle(id)
      setTitleGeneratingIds((previous) => {
        if (!previous.has(id)) return previous
        const next = new Set(previous)
        next.delete(id)
        return next
      })
      setConversations((items) =>
        items.map((item) => (item.id === id ? { ...item, title: updated.title } : item)),
      )
      await loadSidebarData({ silent: true })
    } catch (err) {
      console.error('Failed to regenerate conversation title:', err)
      void notifyError(
        t.chatRegenerateTitleFailed + (err instanceof Error ? err.message : String(err)),
      )
    } finally {
      setTitleGeneratingIds((previous) => {
        if (!previous.has(id)) return previous
        const next = new Set(previous)
        next.delete(id)
        return next
      })
    }
  }

  const handleTogglePinConversation = async (id: string, pinned: boolean) => {
    // 乐观更新：侧栏立刻重排，避免等磁盘写回才跳动。
    setPinOverrides((previous) => (previous[id] === pinned ? previous : { ...previous, [id]: pinned }))
    setConversations((items) =>
      items.map((item) => (item.id === id ? { ...item, pinned } : item)),
    )
    try {
      await chatApi.updateConversation(id, { pinned })
      await loadSidebarData({ silent: true })
    } catch (err) {
      console.error('Failed to pin conversation:', err)
      void notifyError(err instanceof Error ? err.message : String(err))
      await loadSidebarData({ silent: true })
    } finally {
      setPinOverrides((previous) => {
        if (!(id in previous)) return previous
        const next = { ...previous }
        delete next[id]
        return next
      })
    }
  }

  const delegatedScopeIds = (parentId: string): string[] => {
    const ids = [parentId]
    for (const [childId, parent] of Object.entries(delegatedParents)) {
      if (parent.id === parentId) ids.push(childId)
    }
    return ids
  }

  /** 归档：侧栏「最近」不再显示；只在对话库「归档」书架可见。立即乐观隐藏防并发刷新回闪，失败则报错并恢复列表。 */
  const handleArchiveConversation = async (id: string) => {
    const affectedIds = delegatedScopeIds(id)
    const affectedSet = new Set(affectedIds)
    setSuppressedConversationIds((prev) => {
      if (affectedIds.every((targetId) => prev.has(targetId))) return prev
      const next = new Set(prev)
      for (const targetId of affectedIds) next.add(targetId)
      return next
    })
    setConversations((items) => items.filter((item) => !affectedSet.has(item.id)))
    for (const targetId of affectedIds) {
      onForceDropConversation?.(targetId)
    }
    if (currentConversationId && affectedSet.has(currentConversationId)) {
      onConversationDeleted?.(currentConversationId)
    }
    try {
      await chatApi.updateConversation(id, { archived: true })
    } catch (err) {
      console.error('Failed to archive conversation:', err)
      notifyError(err instanceof Error ? err.message : String(err))
    } finally {
      setSuppressedConversationIds((prev) => {
        if (!affectedIds.some((targetId) => prev.has(targetId))) return prev
        const next = new Set(prev)
        for (const targetId of affectedIds) next.delete(targetId)
        return next
      })
      await loadSidebarData({ silent: true })
    }
  }

  const handleDeleteConversation = async (id: string) => {
    if (!(await confirmDialog({ message: t.chatDeleteConversationConfirm, confirmLabel: t.dialogDelete, danger: true }))) return
    const affectedIds = delegatedScopeIds(id)
    const affectedSet = new Set(affectedIds)
    // B3：删"generating"会话先强制清父组件 in-flight/乐观状态，
    // 让乐观合并（visibleConversations）不再保留它。
    for (const targetId of affectedIds) {
      if (generatingConversationIds.has(targetId)) {
        onForceDropConversation?.(targetId)
      }
    }
    if (generatingConversationIds.has(id)) {
      try {
        await chatApi.cancelStream(id)
      } catch (err) {
        console.error('Failed to cancel stream before delete:', err)
      }
    }
    try {
      const warnings = await chatApi.deleteConversation(id)
      // 对话本身已删掉，只是副产物没清干净（典型：工作区里还有进程占着目录）。
      // 以前这类情况整个删除会中止、对话又冒回来，现在只提示一句。
      if (warnings.length > 0) {
        void notifyError(t.chatDeleteConversationPartial + warnings.join('\n'))
      }
    } catch (err) {
      console.error('Failed to delete conversation:', err)
      const message = err instanceof Error ? err.message : String(err)
      void notifyError(t.chatDeleteConversationFailed + message)
    } finally {
      // 无论后端删除成功或抛错，都本地剔除该 id 及受管子对话并刷新侧栏，确保 ghost 立即消失。
      setConversations((items) => items.filter((item) => !affectedSet.has(item.id)))
      for (const targetId of affectedIds) {
        onForceDropConversation?.(targetId)
      }
      if (currentConversationId && affectedSet.has(currentConversationId)) {
        onConversationDeleted?.(currentConversationId)
      }
      await loadSidebarData({ silent: true })
    }
  }

  const handleExportConversation = async (id: string, title: string) => {
    try {
      const path = await save({
        defaultPath: conversationMarkdownFilename(title),
        filters: [{ name: 'Markdown', extensions: ['md'] }],
      })
      if (!path) return
      await chatApi.exportConversationMarkdown(id, path, lang)
    } catch (err) {
      const prefix = t.chatExportFailed
      const message = err instanceof Error ? err.message : String(err)
      void notifyError(`${prefix}${message}`)
    }
  }

  const handleMoveConversationToProject = async (id: string, projectId: string | undefined) => {
    try {
      const conversation = await chatApi.updateConversation(id, { projectId: projectId ?? null })
      const conversationProjectId = conversation.project_id ?? conversation.projectId ?? null
      if (
        currentConversationId === id &&
        selectedProject &&
        conversationProjectId !== selectedProject.id
      ) {
        onConversationDeleted?.(id)
      }
      await loadSidebarData({ silent: true })
    } catch (err) {
      console.error('Failed to move conversation:', err)
      void notifyError(err instanceof Error ? err.message : String(err))
    }
  }

  const handleMoveConversationToSet = async (id: string, setId: string | undefined) => {
    try {
      const conversation = await chatApi.updateConversation(id, { setId: setId ?? null })
      const conversationSetId = conversation.set_id ?? conversation.setId ?? null
      // 当前打开的对话被移出当前选中集，则从主视图移除（与项目逻辑一致）。
      if (currentConversationId === id && selectedSet && conversationSetId !== selectedSet.id) {
        onConversationDeleted?.(id)
      }
      await loadSidebarData({ silent: true })
    } catch (err) {
      console.error('Failed to move conversation to set:', err)
      void notifyError(err instanceof Error ? err.message : String(err))
    }
  }

  const openCreateSetDialog = () => {
    setDialogSet(null)
    setSetDialogError('')
  }

  const openSetMenu = (setId: string, button: HTMLButtonElement) => {
    const rect = button.getBoundingClientRect()
    setSetMenuState({ setId, anchor: { left: rect.right - 180, top: rect.bottom + 4 } })
  }

  const handleSaveSet = async (
    name: string,
    systemPrompt: string,
    defaultAssistantId: string | null,
    color: string | null,
  ) => {
    setSetDialogSaving(true)
    setSetDialogError('')
    try {
      const set = dialogSet
        ? await chatApi.updateSet(dialogSet.id, { name, systemPrompt, defaultAssistantId, color })
        : await chatApi.createSet(name, systemPrompt, defaultAssistantId, color)
      onSelectSet(set)
      await loadSidebarData({ silent: true })
      setDialogSet(undefined)
    } catch (err) {
      setSetDialogError(typeof err === 'string' ? err : (err as Error).message || t.chatSetSaveFailed)
    } finally {
      setSetDialogSaving(false)
    }
  }

  const handleDeleteSet = async (set: ChatSet) => {
    if (!(await confirmDialog({ message: t.chatDeleteSetConfirm.replace('{name}', () => set.name), confirmLabel: t.dialogDelete, danger: true }))) {
      return
    }
    try {
      await chatApi.deleteSet(set.id)
      if (selectedSet?.id === set.id) {
        onSelectSet(null)
        if (currentConversationId) onConversationDeleted?.(currentConversationId)
      }
      await loadSidebarData({ silent: true })
    } catch (err) {
      console.error('Failed to delete set:', err)
      void notifyError(err instanceof Error ? err.message : String(err))
    }
  }

  const openSectionMenu = () => {
    // toggle：开着就关，关着就按位置打开。
    if (sectionMenuAnchor) {
      setSectionMenuAnchor(null)
      return
    }
    const button = sectionMenuButtonRef.current
    if (!button) return
    const rect = button.getBoundingClientRect()
    // 菜单右对齐到按钮，但窄侧栏里会顶到窗口左缘 → 夹住至少 8px 边距。
    setSectionMenuAnchor({ left: Math.max(8, rect.right - 200), top: rect.bottom + 4 })
  }

  function openCreateProjectDialog() {
    setDialogProject(null)
    setProjectError('')
  }

  useImperativeHandle(createProjectRef, () => openCreateProjectDialog, [])

  const openProjectMenu = (projectId: string, button: HTMLButtonElement) => {
    const rect = button.getBoundingClientRect()
    setProjectMenuState({
      projectId,
      anchor: { left: rect.right - 180, top: rect.bottom + 4 },
    })
  }

  const handleCreateProject = (request: ProjectCreateRequest) => saveProject(() => request.kind === 'clone'
    ? chatApi.cloneProject(request.url, request.parentDir, request.name)
    : request.ensureRootDir
      ? chatApi.createProject(request.name, null, null, request.rootPath, { ensureRootDir: true })
      : chatApi.createProject(request.name, null, null, request.rootPath))

  const handleUpdateProject = (project: ChatProject, name: string, rootPath?: string | null) =>
    saveProject(() => chatApi.updateProject(project.id, { name, rootPath }))

  /** 新建与编辑共用的收尾：选中项目、刷新侧栏、关闭弹窗；失败留在弹窗里显示。 */
  const saveProject = async (run: () => Promise<ChatProject>) => {
    setProjectSaving(true)
    setProjectError('')
    try {
      const project = await run()
      onSelectProject(project)
      await loadSidebarData({ silent: true })
      if (flatView) setFlatScope(`project:${project.id}`)
      setDialogProject(undefined)
    } catch (err) {
      setProjectError(typeof err === 'string' ? err : (err as Error).message || t.chatProjectSaveFailed)
    } finally {
      setProjectSaving(false)
    }
  }

  const handleOpenProjectFolder = async (project: ChatProject) => {
    try {
      await chatApi.openProjectFolder(project.id)
    } catch (err) {
      void notifyError(typeof err === 'string' ? err : (err as Error).message || t.chatOpenProjectFolderFailed)
    }
  }

  const handleDeleteProject = async (project: ChatProject) => {
    if (!(await confirmDialog({ message: t.chatDeleteProjectConfirm.replace('{name}', () => project.name), confirmLabel: t.dialogDelete, danger: true }))) {
      return
    }
    try {
      await chatApi.deleteProject(project.id)
      if (selectedProject?.id === project.id) {
        onSelectProject(null)
        if (currentConversationId) onConversationDeleted?.(currentConversationId)
      }
      await loadSidebarData({ silent: true })
    } catch (err) {
      console.error('Failed to delete project:', err)
      void notifyError(err instanceof Error ? err.message : String(err))
    }
  }

  const handleClearAllConversations = async () => {
    const targetConversations = flatView ? flatConversations : selectedProject
      ? conversations.filter((conv) => !isBotConversation(conv) && conversationBelongsToProject(conv, selectedProject))
      : conversations.filter((conv) => !isBotConversation(conv))
    if (targetConversations.length === 0) return
    const confirmText = flatView
      ? t.chatSidebarClearConfirm
      : selectedProject
      ? t.chatDeleteAllInProjectConfirm.replace('{name}', () => selectedProject.name)
      : t.chatDeleteAllConfirm
    if (!(await confirmDialog({ message: confirmText.replace('{count}', String(targetConversations.length)), confirmLabel: t.dialogDelete, danger: true }))) return
    try {
      const results = await Promise.allSettled(
        targetConversations.map((conv) => chatApi.deleteConversation(conv.id)),
      )
      const affectedIds = new Set<string>()
      const failedMessages: string[] = []
      results.forEach((result, index) => {
        const conv = targetConversations[index]
        if (result.status === 'fulfilled') {
          for (const targetId of delegatedScopeIds(conv.id)) {
            affectedIds.add(targetId)
            onForceDropConversation?.(targetId)
          }
        } else {
          failedMessages.push(result.reason instanceof Error ? result.reason.message : String(result.reason))
        }
      })
      if (currentConversationId && affectedIds.has(currentConversationId)) {
        onConversationDeleted?.(currentConversationId)
      }
      if (failedMessages.length > 0) {
        console.error('Failed to clear conversations:', failedMessages)
        void notifyError(t.chatDeleteConversationFailed + failedMessages[0])
      }
    } catch (err) {
      console.error('Failed to clear conversations:', err)
      const message = err instanceof Error ? err.message : String(err)
      void notifyError(t.chatDeleteConversationFailed + message)
    } finally {
      await loadSidebarData({ silent: true })
    }
  }

  const delegatedParent = activeCurrentConversationId ? delegatedParents[activeCurrentConversationId] : undefined
  const sidebarConversationId = delegatedParent?.id ?? activeCurrentConversationId
  const sidebarOpenConversation = delegatedParent
    ?? (activeOpenConversation && !delegatedParents[activeOpenConversation.id] ? activeOpenConversation : null)

  const visibleConversations = useMemo(() => {
    // 侧栏永不展示已归档（后端 list 也会滤；这里再兜一层防脏数据/旧索引）
    const active = conversations.filter(
      (item) => !item.archived && !suppressedConversationIds.has(item.id),
    )
    // 当前打开的对话即使已被归档 / 不在最近 80 里，也要留在侧栏，否则用户对着正文找不到入口。
    // 刚从侧栏归档的除外：那条在 suppressed 里，不能又并回来。
    const withOpen = (() => {
      if (!sidebarOpenConversation || suppressedConversationIds.has(sidebarOpenConversation.id)) return active
      if (active.some((item) => item.id === sidebarOpenConversation.id)) return active
      return [{ ...sidebarOpenConversation, archived: false }, ...active]
    })()
    if (activeOptimisticConversations.length === 0) return applyPinOverrides(withOpen, pinOverrides)
    const realById = new Map(withOpen.map((item) => [item.id, item]))
    const visibleOptimisticConversations = activeOptimisticConversations.filter((item) => {
      if (item.archived || suppressedConversationIds.has(item.id) || delegatedParents[item.id]) return false
      const real = realById.get(item.id)
      // 真实列表里没有 → 保留。新会话从创建到首次 refetch 之间只存在于乐观列表；run 刚结束
      // 的那次 commit 里 generating 已清、refetch 还没落地，此刻若按 generating 判丢弃，
      // 行会卸载一帧、refetch 后再以最终标题重建 —— SwapTitle 首挂不播，标题打字机整个失效
      // （这正是「首轮生成完标题打出来」的主场景）。归档/删除的幽灵不再靠这里拦：
      // 删除/归档路径走 onForceDropConversation 即时摘除，其余由 refetch 落地时父组件的
      // onConversationsLoaded 剪枝（只留仍在 generating 的乐观项）兜底。
      if (!real) return true
      if (effectiveGeneratingConversationIds.has(item.id)) return true
      // 真实条目仍是占位标题「新对话」说明它落后于乐观条目（乐观条目持有刚持久化的最新数据）：
      // 首轮完成后、refetch 落地前，真实列表里这条还是旧快照 —— 直接切过去会让标题动效
      // 先倒退成「新对话」再跳成生成标题，且行实例销毁重建导致 SwapTitle 过渡不触发。
      return isPlaceholderTitle(real.title)
    }).map((item) => overlayOptimisticConversation(item, realById.get(item.id)))
    if (visibleOptimisticConversations.length === 0) return applyPinOverrides(withOpen, pinOverrides)
    const optimisticIds = new Set(visibleOptimisticConversations.map((item) => item.id))
    return applyPinOverrides([
      ...visibleOptimisticConversations,
      ...withOpen.filter((item) => !optimisticIds.has(item.id)),
    ], pinOverrides)
  }, [conversations, delegatedParents, effectiveGeneratingConversationIds, sidebarOpenConversation, activeOptimisticConversations, pinOverrides, suppressedConversationIds])

  const projectConversationMap = useMemo(() => {
    const map = new Map<string, ForkConversationGroup[]>()
    projects.forEach((project) => {
      const inProject = visibleConversations.filter(
        (conversation) => !isBotConversation(conversation) && conversationBelongsToProject(conversation, project),
      )
      // 先按分叉关系收拢，再按置顶与手动钉住顺序排顶层主对话，保证预览截断与拖拽下标一致。
      map.set(
        project.id,
        orderForkedGroupConversations(inProject, conversationPins[project.id] ?? []),
      )
    })
    return map
  }, [conversationPins, isBotConversation, projects, visibleConversations])

  const otherThreads = useMemo(() => otherDeviceThreads(directory.devices), [directory.devices])
  // Keep each host's position stable as its summaries become editable rows.
  const deviceOrder = directory.hosts.map(entry => entry.target.environmentId)
  const activeIndex = deviceOrder.indexOf(directory.owner)
  const groupKey = (kind: 'project' | 'set', id: string) =>
    scopedEntityKey(directory.owner, kind + ':' + id)
  // Keep all project headers in place until the newly opened host is editable.
  const rememberPins = activeDevice?.rememberPins
  useLayoutEffect(() => {
    if (groupsReady && pinScope.current === environmentReadScope() && view.environmentId === directory.owner) {
      rememberPins?.(conversationPins, rowScope.current === pinScope.current ? conversations : undefined)
    }
  }, [groupsReady, rememberPins, conversationPins, conversations, view, directory.owner])
  const showingSummary = !!onNavigateDevice && !!activeDevice?.snapshot && (!groupsReady || !rowsReady)
  const groupHosts = showingSummary ? directory.catalog : directory.devices
  const groupThreads = useMemo(() => groupHosts === directory.devices ? otherThreads : otherDeviceThreads(groupHosts),
    [groupHosts, directory.devices, otherThreads])
  const toggleGroup = (key: string) => (previous: Set<string>) => {
    const next = new Set(previous)
    if (!next.delete(key)) next.add(key)
    return next
  }
  const deviceGroups = (kind: 'project' | 'set', position: 'before' | 'after') => {
    if (!onNavigateDevice) return null
    const collection = { project: 'projects', set: 'sets' } as const
    const hosts = groupHosts.filter(host => host.snapshot?.[collection[kind]].length &&
      (deviceOrder.indexOf(host.environmentId) < activeIndex) === (position === 'before'))
    if (!hosts.length) return null
    return hosts.map(host => (
      <DeviceGroups key={host.environmentId} host={host} kind={kind} threads={groupThreads} previewLimit={PROJECT_PREVIEW_LIMIT}
        navigate={onNavigateDevice} lang={lang} collapsed={collapsedGroups} showAll={expandedLists}
        activeConversationId={sidebarConversationId}
        activeEnvironmentId={directory.owner}
        onToggle={key => setCollapsedGroups(toggleGroup(key))}
        onToggleAll={key => setExpandedLists(toggleGroup(key))} />
    ))
  }
  const visibleProjects = useMemo(() => showingSummary ? [] : projects, [showingSummary, projects])

  // ── 侧栏分组的手动顺序（docs/adr/0004）。数组顺序就是显示顺序，时间不参与。
  // 插入线式拖拽：只有被拖那行浮起，其余行不动，目标位置画线 —— 所以不要求行高相等，
  // 可展开的分组行直接能拖，不需要「拖拽时先全折叠」。
  const groupScrollRef = useRef<HTMLDivElement>(null)
  const lastScrollTopRef = useRef(0)
  const scrollContextRef = useRef({ activeTab, flatView })
  const scrollOwnerRef = useRef<object>({})
  const scrollIdleTimerRef = useRef<number | null>(null)
  useEffect(() => {
    const owner = scrollOwnerRef.current
    return () => {
      if (scrollIdleTimerRef.current !== null) {
        window.clearTimeout(scrollIdleTimerRef.current)
        scrollIdleTimerRef.current = null
      }
      setListScrolling(false, owner)
    }
  }, [])
  const handleGroupListScroll = useCallback(() => {
    const el = groupScrollRef.current
    if (el && (el.scrollTop > 0 || el.scrollHeight > el.clientHeight)) {
      lastScrollTopRef.current = el.scrollTop
    }
    const owner = scrollOwnerRef.current
    setListScrolling(true, owner)
    if (scrollIdleTimerRef.current !== null) {
      window.clearTimeout(scrollIdleTimerRef.current)
    }
    scrollIdleTimerRef.current = window.setTimeout(() => {
      scrollIdleTimerRef.current = null
      setListScrolling(false, owner)
    }, 160)
  }, [])
  useLayoutEffect(() => {
    const el = groupScrollRef.current
    const prev = scrollContextRef.current
    if (prev.activeTab !== activeTab || prev.flatView !== flatView) {
      scrollContextRef.current = { activeTab, flatView }
      lastScrollTopRef.current = el?.scrollTop ?? 0
      return
    }
    if (!el) return
    const saved = lastScrollTopRef.current
    if (saved > 0 && Math.abs(el.scrollTop - saved) > 1) {
      const maxScroll = Math.max(0, el.scrollHeight - el.clientHeight)
      if (maxScroll > 0) {
        el.scrollTop = Math.min(saved, maxScroll)
      }
    }
  }, [activeTab, flatView, view, directory.owner, rowsReady, groupsReady, showingSummary])
  // 侧栏会话列表滚动条：滚动时才出现（.kv-scrollbar-autohide + .is-scrolling）
  useScrollingFlag(groupScrollRef)
  const projectIds = useMemo(() => visibleProjects.map((project) => project.id), [visibleProjects])
  const setIds = useMemo(() => showingSummary ? [] : sets.map((set) => set.id), [showingSummary, sets])

  const projectDrag = useInsertionReorder({
    listRef: groupScrollRef,
    rowSelector: '.kv-sidebar-group',
    onDrop: (id, toIndex) => {
      const nextIds = moveIdToIndex(projectIds, id, toIndex)
      setProjects((previous) => applyIdOrder(previous, nextIds))
      void chatApi.reorderProjects(nextIds).catch((err) => {
        console.error('Failed to reorder projects:', err)
        void loadSidebarData({ silent: true })
      })
    },
  })

  // 集/项目里的对话：拖到哪一行就钉在那一行，其余仍按更新时间填空位。
  // 一个 hook 实例服务所有分组 —— 取样范围由把手最近的 [data-reorder-scope] 决定，
  // 所以多个分组同时展开时不会互串。「最近」平铺列表不传 reorder，因此不可拖。
  const conversationDrag = useInsertionReorder({
    listRef: groupScrollRef,
    rowSelector: '[data-reorder-conv]',
    // 会话标题主要用来点击切换，给触控板按下时的轻微滑动留出余量。
    verticalDragThreshold: 12,
    onDrop: (id, toIndex, groupId) => {
      if (!groupId) return
      const nextPins = withPinAt(conversationPins[groupId] ?? [], id, toIndex)
      setConversationPins((previous) => ({ ...previous, [groupId]: nextPins }))
      void chatApi.setConversationPins(groupId, nextPins).catch((err) => {
        console.error('Failed to save conversation pins:', err)
        void loadSidebarData({ silent: true })
      })
    },
  })

  const conversationReorderFor = useCallback(
    (groupId: string) => ({
      scopeId: groupId,
      draggingId: conversationDrag.draggingId,
      startDrag: conversationDrag.startDrag,
    }),
    [conversationDrag.draggingId, conversationDrag.startDrag],
  )

  const setDrag = useInsertionReorder({
    listRef: groupScrollRef,
    rowSelector: '.kv-sidebar-group',
    onDrop: (id, toIndex) => {
      const nextIds = moveIdToIndex(setIds, id, toIndex)
      setSets((previous) => applyIdOrder(previous, nextIds))
      void chatApi.reorderSets(nextIds).catch((err) => {
        console.error('Failed to reorder sets:', err)
        void loadSidebarData({ silent: true })
      })
    },
  })

  // 跟着指针走的浮起卡片：源行留在原位变淡作占位，这张卡表示「正在搬的是这个」。
  const dragGhost = useMemo(() => {
    const active = projectDrag.draggingId
      ? { drag: projectDrag, label: projects.find((p) => p.id === projectDrag.draggingId)?.name }
      : setDrag.draggingId
        ? { drag: setDrag, label: sets.find((s) => s.id === setDrag.draggingId)?.name }
        : conversationDrag.draggingId
          ? {
              drag: conversationDrag,
              label: (() => {
                const conv = visibleConversations.find((c) => c.id === conversationDrag.draggingId)
                if (!conv) return undefined
                return displayConversationTitle(conv.title, conv.preview) || t.chatLibUntitled
              })(),
            }
          : null
    if (!active?.label || !active.drag.ghostPos) return null
    return { label: active.label, ...active.drag.ghostPos }
  }, [conversationDrag, projectDrag, projects, setDrag, sets, t.chatLibUntitled, visibleConversations])

  const setConversationMap = useMemo(() => {
    const map = new Map<string, ForkConversationGroup[]>()
    sets.forEach((set) => {
      map.set(
        set.id,
        orderForkedGroupConversations(
          visibleConversations.filter(
            (conversation) =>
              !isBotConversation(conversation) && (conversation.set_id ?? conversation.setId) === set.id,
          ),
          conversationPins[set.id] ?? [],
        ),
      )
    })
    return map
  }, [conversationPins, isBotConversation, sets, visibleConversations])

  // 「最近」标签：跨集/项目的全部普通对话（严格排除 Bot 对话），按分叉收拢后置顶在前、家族最近活跃时间倒序。
  const recentConversations = useMemo(
    () =>
      flattenForkGroups(
        orderForkedRecentConversations(
          visibleConversations.filter((c) => !isBotConversation(c)),
        ),
      ),
    [isBotConversation, visibleConversations],
  )

  const linkedScopes = flatView ? directory.devices.flatMap(host => {
    if (!host.ready || !host.snapshot) return []
    const environmentId = host.environmentId
    const scope = (kind: 'project' | 'set', id: string, name: string) => ({
      value: 'linked:' + scopedEntityKey(environmentId, kind + ':' + id),
      label: (kind === 'project' ? t.chatTabProjects : t.chatSetPrefix) + ' · ' + name,
      title: name + ' · ' + host.label,
      trailingIcon: <ProjectEnvironmentBadge project={{ id: `${kind}-${id}`, environmentId }} variant="emblem" />,
      target: { kind, environmentId, id },
    })
    return [
      ...host.snapshot.projects.filter(p => p.archivedAt == null).map(p => scope('project', p.id, p.name)),
      ...host.snapshot.sets.map(set => scope('set', set.id, set.name)),
    ]
  }) : []
  const flatScopeOptions = [
    { value: 'all', label: t.chatSidebarAll },
    { value: 'ungrouped', label: t.chatSidebarUngrouped },
    ...projects.map(project => ({ value: `project:${project.id}`, label: `${t.chatTabProjects} · ${project.name}`, trailingIcon: flatView ? <ProjectEnvironmentBadge project={project} variant="emblem" /> : null })),
    ...sets.map(set => ({ value: `set:${set.id}`, label: `${t.chatSetPrefix} · ${set.name}`, trailingIcon: flatView ? <ProjectEnvironmentBadge project={{ id: `set-${set.id}` }} variant="emblem" /> : null })),
    ...linkedScopes,
  ]
  // A removed group falls back to the full list, without changing navigation.
  const effectiveFlatScope = flatScopeOptions.some(option => option.value === flatScope) ? flatScope : 'all'
  const flatProject = projects.find(project => effectiveFlatScope === `project:${project.id}`)
  const flatSet = sets.find(set => effectiveFlatScope === `set:${set.id}`)
  const flatScopeLabel = flatProject?.name ?? flatSet?.name
    ?? (effectiveFlatScope === 'ungrouped' ? t.chatSidebarUngrouped : t.chatSidebarAll)
  const flatConversations = useMemo(
    () =>
      recentConversations.filter(conversation => {
        const projectId = conversationProjectId(conversation)
          ?? projects.find(project => project.name === conversation.folder)?.id
        const setId = conversation.set_id ?? conversation.setId
        if (effectiveFlatScope === 'all') return true
        if (effectiveFlatScope === 'ungrouped') return !projectId && !setId && !conversation.folder
        return effectiveFlatScope === (setId ? `set:${setId}` : `project:${projectId}`)
      }),
    [effectiveFlatScope, projects, recentConversations],
  )
  const listedConversations = useMemo(() => {
    const scoped = flatView
      ? flatConversations
      // 只影响经典视图「最近」的显示；分组列表、搜索与清空不受影响。
      : recentConversations.filter(conversation =>
        (!recentHidesProjects || !projects.some(project => conversationBelongsToProject(conversation, project)))
        && (!recentHidesSets || !(conversation.set_id ?? conversation.setId)))
    return flattenForkGroups(orderForkedRecentConversations(scoped))
  }, [flatView, flatConversations, recentConversations, recentHidesProjects, recentHidesSets, projects])
  // Keep the authorized, navigation-only directory on screen until the editor owns its rows.
  const recentThreads = useMemo(() => {
    if (rowsReady || !activeDevice?.snapshot) return otherThreads
    const owned = new Set(visibleConversations.map(item => item.id))
    return [...otherThreads, ...otherDeviceThreads([activeDevice]).filter(row => !owned.has(row.thread.id))]
  }, [rowsReady, activeDevice, otherThreads, visibleConversations])
  const listedDeviceThreads = recentThreads.filter(({ thread }) => flatView
    ? effectiveFlatScope === 'all' || (effectiveFlatScope === 'ungrouped' && !thread.projectId && !thread.setId)
    : (!recentHidesProjects || !thread.projectId) && (!recentHidesSets || !thread.setId))
  const openFlatScope = (scope: string) => {
    const linked = linkedScopes.find(item => item.value === scope)
    if (linked) {
      onNavigateDevice?.(linked.target)
      return
    }
    setFlatScope(scope)
    const project = projects.find(item => scope === `project:${item.id}`)
    const set = sets.find(item => scope === `set:${item.id}`)
    if (project) onSelectProject(project)
    else if (set) onSelectSet(set)
    else if (scope === 'ungrouped') onSelectProject(null)
  }
  const newListedConversation = () => {
    if (flatView && effectiveFlatScope !== 'all') {
      const project = projects.find(item => effectiveFlatScope === `project:${item.id}`)
      const set = sets.find(item => effectiveFlatScope === `set:${item.id}`)
      if (set) onSelectSet(set)
      else onSelectProject(project ?? null)
      return
    }
    onNewConversation()
  }

  const clearableConversationCount = flatView ? flatConversations.length : activeSelectedProject
    ? conversations.filter((conv) => !isBotConversation(conv) && conversationBelongsToProject(conv, activeSelectedProject)).length
    : conversations.filter((conv) => !isBotConversation(conv)).length

  const canShowRecent = (flatView || activeTab === 'conversations') && !!onNavigateDevice && listedDeviceThreads.length > 0
  const canShowGroups = !flatView && activeTab !== 'conversations' && directory.catalog.some(host => host.snapshot)
  const showInitialSkeleton = loading && !canShowGroups && !canShowRecent && !everReady
  if (!showInitialSkeleton && !everReady) {
    setEverReady(true)
  }
  const projectGroupIds = [...projectIds.map(id => groupKey('project', id)), ...groupHosts.flatMap(host =>
    host.snapshot?.projects.filter(project => project.archivedAt == null).map(project => scopedEntityKey(host.environmentId, 'project:' + project.id)) ?? [])]
  const allVisibleProjectsCollapsed = projectGroupIds.length > 0 && projectGroupIds.every(id => collapsedGroups.has(id))

  const setGroupIds = [...setIds.map(id => groupKey('set', id)), ...groupHosts.flatMap(host =>
    host.snapshot?.sets.map(set => scopedEntityKey(host.environmentId, 'set:' + set.id)) ?? [])]
  const allVisibleSetsCollapsed = setGroupIds.length > 0 && setGroupIds.every(id => collapsedGroups.has(id))

  const menuSet = setMenuState ? sets.find((set) => set.id === setMenuState.setId) : undefined

  const closeSearch = useCallback(() => {
    onSearchOpenChange(false)
  }, [onSearchOpenChange])

  const openSessionLibraryFromSearch = useCallback(() => {
    onSearchOpenChange(false)
    onOpenSettings('sessions')
  }, [onOpenSettings, onSearchOpenChange])

  const menuProject = projectMenuState
    ? projects.find((project) => project.id === projectMenuState.projectId)
    : undefined

  const [prevSettingsActive, setPrevSettingsActive] = useState(settingsActive)
  const [uncoveringSettings, setUncoveringSettings] = useState(false)
  if (prevSettingsActive !== settingsActive) {
    setUncoveringSettings(Boolean(prevSettingsActive && !settingsActive))
    setPrevSettingsActive(settingsActive)
  }
  useEffect(() => {
    if (!uncoveringSettings) return
    const timer = window.setTimeout(() => setUncoveringSettings(false), 220)
    return () => window.clearTimeout(timer)
  }, [uncoveringSettings])

  return (
    <>
      <aside
        ref={asideRef}
        className={`chat-sidebar-shell relative flex shrink-0 flex-col overflow-hidden${
          collapsed ? ' is-collapsed' : ''
        }${settingsActive ? ' is-settings-cover' : ''}${uncoveringSettings && !collapsed ? ' is-settings-uncover' : ''}`}
        aria-hidden={collapsed}
      >
        {!collapsed && (
          <div
            className="chat-sidebar-resize"
            data-tauri-drag-region="false"
            onPointerDown={handleResizeStart}
          />
        )}
        {/* 侧栏内顶栏行只在 macOS 存在：那两枚按钮要贴着系统交通灯排。
            Windows / Linux 已把它们常驻到全宽标题栏带（见 ChatTitlebar），此处渲染会重复。 */}
        {usesNativeTitlebar && (
          <div
            className={`chat-titlebar-row chat-sidebar-titlebar-row flex shrink-0 gap-2 ${chatTitlebarMacInsetClass} pr-3`}
            data-tauri-drag-region
          >
            <ChatTitlebarActions
              sidebarExpanded
              onToggleSidebar={onToggleCollapsed}
              onNewConversation={newListedConversation}
            />
            <div className="min-w-0 flex-1" data-tauri-drag-region />
          </div>
        )}

      <nav
        className={`shrink-0 space-y-0.5 px-2 pb-2 ${usesNativeTitlebar ? '' : 'pt-2'}`}
        data-tauri-drag-region="false"
      >
        <div className="flex items-center gap-1 pr-1">
          <div className="min-w-0 flex-1">
            <NavRow
              icon={<ComposeIcon size={18} strokeWidth={1.75} />}
              label={t.chatNewChat}
              onClick={newListedConversation}
            />
          </div>
          <IconButton
            size="md"
            variant="ghost"
            className="kv-nav-motion"
            label={t.chatSearch}
            aria-expanded={searchOpen}
            onClick={() => onSearchOpenChange(true)}
          >
            <SearchNavIcon size={18} strokeWidth={1.75} />
          </IconButton>
        </div>
        <NavRow
          icon={<TasksIcon size={18} strokeWidth={1.75} />}
          label={t.chatNavTasks}
          onClick={() => onOpenExtensionsItem('tasks')}
          active={extensionsActive === 'tasks'}
        />
        {onOpenDevices && (
          <div className="flex items-center gap-1 pr-1">
            <NavRow icon={<DeviceGlyph size={18} />} label={lang === 'zh' ? '多设备工作台' : 'Device workbench'}
              onClick={() => onOpenDevices()} />
            {unreadNotices > 0 && (
              <IconButton size="md" variant="ghost" label={(lang === 'zh' ? '未读通知' : 'Unread notifications') + ' · ' + unreadNotices}
                onClick={() => onOpenDevices(undefined, true)}>
                <span className="rounded-md bg-[var(--accent)] px-1.5 text-[11px] leading-[18px] tabular-nums text-[var(--text-onaccent)]">
                  {unreadNotices > 99 ? '99+' : unreadNotices}
                </span>
              </IconButton>
            )}
          </div>
        )}
        <ExtensionsNav
          shortcuts={extensionShortcuts}
          activeItem={extensionsActive === 'tasks' ? null : extensionsActive}
          onSelectItem={onOpenExtensionsItem}
        />
      </nav>

      <div className="mx-2 border-t border-[color-mix(in_srgb,var(--text)_8%,transparent)]" />

      <SidebarBotsSection
        onCollaborate={directory.hosts.length > 1 ? onOpenDevices : undefined}
        directory={directory}
        onNavigateDevice={onNavigateDevice}
        lang={lang}
        conversations={visibleConversations}
        conversationPins={conversationPins}
        onSaveConversationPins={(groupId, nextPins) => {
          setConversationPins((previous) => ({ ...previous, [groupId]: nextPins }))
          void chatApi.setConversationPins(groupId, nextPins).catch((err) => {
            console.error('Failed to save bot conversation pins:', err)
            void loadSidebarData({ silent: true })
          })
        }}
        currentConversationId={sidebarConversationId}
        generatingConversationIds={effectiveGeneratingConversationIds}
        waitingConversations={waitingConversations}
        titleGeneratingConversationIds={titleGeneratingIds}
        conversationRunMarks={conversationRunMarks}
        scheduledTaskNamesByConversation={scheduledTaskNamesByConversation}
        onSelectConversation={onSelectConversation}
        onOpenInPopout={onOpenInPopout}
        onRenameConversation={handleRenameConversation}
        onRegenerateConversationTitle={handleRegenerateConversationTitle}
        onTogglePinConversation={handleTogglePinConversation}
        onArchiveConversation={handleArchiveConversation}
        onExportConversation={handleExportConversation}
        onDeleteConversation={handleDeleteConversation}
        onConversationDeleted={onConversationDeleted}
        onSidebarMutated={() => {
          void loadSidebarData({ silent: true })
        }}
      />

      <div className="flex min-h-0 flex-1 flex-col" data-tauri-drag-region="false">
        {showInitialSkeleton ? (
          <div className="space-y-1.5 px-1 py-3" aria-label={t.chatLoading} aria-busy="true">
            {[0, 1, 2, 3, 4, 5].map((i) => (
              <div key={i} className="kv-skeleton h-8 rounded-lg" />
            ))}
          </div>
        ) : (
          <>
            <div className={flatView ? 'flex items-center justify-between px-2 py-1' : 'flex flex-wrap items-center justify-between gap-y-1 px-2 pt-1.5'}>
              {flatView ? (
                <Select
                  className="min-w-0 flex-1"
                  ariaLabel={t.chatSidebarScope}
                  value={effectiveFlatScope}
                  onChange={openFlatScope}
                  options={flatScopeOptions}
                  triggerLabel={flatScopeLabel}
                  triggerIcon={flatProject
                    ? <ProjectIcon workdir={flatProject.root_path ?? flatProject.rootPath} color={flatProject.color} name={flatProject.name} />
                    : flatSet
                      ? <Layers size={16} style={flatSet.color ? { color: flatSet.color } : undefined} />
                      : undefined}
                />
              ) : (
              <div className="flex shrink-0 items-center gap-1 whitespace-nowrap text-[13px] font-semibold">
                {([
                  ['conversations', t.chatTabRecent],
                  ['sets', t.chatTabSets],
                  ['projects', t.chatTabProjects],
                ] as const).flatMap(([tab, label], i) => {
                  const button = (
                    <button
                      key={tab}
                      type="button"
                      onClick={() => {
                        setActiveTab(tab)
                        rememberSidebarTab(tab)
                      }}
                      className={`shrink-0 rounded-md px-1 py-0.5 transition-colors ${
                        activeTab === tab
                          ? 'text-neutral-900'
                          : 'text-neutral-400 hover:text-neutral-600 dark:text-neutral-500'
                      }`}
                      aria-current={activeTab === tab}
                    >
                      {label}
                    </button>
                  )
                  return i === 0
                    ? [button]
                    : [
                        <span key={`sep-${tab}`} className="text-neutral-300 dark:text-neutral-700">
                          /
                        </span>,
                        button,
                      ]
                })}
              </div>
              )}
              <div className="ml-auto flex shrink-0 items-center gap-1">
                {flatView && (
                  <>
                    <IconButton size="sm" label={t.chatNewProject} onClick={openCreateProjectDialog}>
                      <FolderPlus size={16} />
                    </IconButton>
                    <IconButton size="sm" label={t.chatSidebarNewInScope} onClick={newListedConversation}>
                      <SquarePen size={16} />
                    </IconButton>
                  </>
                )}
                {(flatView || activeTab === 'conversations') && (
                  <IconButton
                    ref={sectionMenuButtonRef}
                    size="sm"
                    onClick={openSectionMenu}
                    className={sectionMenuAnchor ? 'bg-neutral-900/[0.06] text-neutral-600' : ''}
                    label={t.chatConversationListActions}
                    aria-haspopup="menu"
                    aria-expanded={sectionMenuAnchor !== null}
                  >
                    <MoreHorizontal size={15} />
                  </IconButton>
                )}
                {!flatView && activeTab === 'sets' && (
                  <>
                    <IconButton
                      size="sm"
                      onClick={() => {
                        setCollapsedGroups((previous) => {
                          const next = new Set(previous)
                          if (allVisibleSetsCollapsed) {
                            setGroupIds.forEach(id => next.delete(id))
                          } else {
                            setGroupIds.forEach(id => next.add(id))
                          }
                          return next
                        })
                      }}
                      label={allVisibleSetsCollapsed ? t.chatExpandAllSets : t.chatCollapseAllSets}
                    >
                      {allVisibleSetsCollapsed
                        ? <ChevronsUpDown size={15} strokeWidth={1.75} />
                        : <ChevronsDownUp size={15} strokeWidth={1.75} />}
                    </IconButton>
                    <IconButton
                      size="sm"
                      onClick={openCreateSetDialog}
                      label={t.chatNewSet}
                    >
                      <Plus size={15} strokeWidth={2} />
                    </IconButton>
                  </>
                )}
                {!flatView && activeTab === 'projects' && (
                  <>
                    <IconButton
                      size="sm"
                      onClick={() => {
                        setCollapsedGroups((previous) => {
                          const next = new Set(previous)
                          if (allVisibleProjectsCollapsed) {
                            projectGroupIds.forEach(id => next.delete(id))
                          } else {
                            projectGroupIds.forEach(id => next.add(id))
                          }
                          return next
                        })
                      }}
                      label={allVisibleProjectsCollapsed ? t.chatExpandAllProjects : t.chatCollapseAllProjects}
                    >
                      {allVisibleProjectsCollapsed
                        ? <ChevronsUpDown size={15} strokeWidth={1.75} />
                        : <ChevronsDownUp size={15} strokeWidth={1.75} />}
                    </IconButton>
                    <IconButton
                      size="sm"
                      onClick={openCreateProjectDialog}
                      label={t.chatNewProject}
                      title={`${t.chatNewProject} (${modLabel}P)`}
                    >
                      <FolderPlus size={15} strokeWidth={1.75} />
                    </IconButton>
                  </>
                )}
              </div>
            </div>

            <div
              ref={groupScrollRef}
              onScroll={handleGroupListScroll}
              className="kv-sidebar-groups custom-scrollbar kv-scrollbar-autohide relative min-h-0 flex-1 overflow-y-auto"
              data-tauri-drag-region="false"
            >
            {(projectDrag.lineTop ?? setDrag.lineTop ?? conversationDrag.lineTop) !== null && (
              <div
                className="kv-reorder-line"
                style={{
                  top: `${projectDrag.lineTop ?? setDrag.lineTop ?? conversationDrag.lineTop ?? 0}px`,
                }}
              />
            )}
            {dragGhost &&
              createPortal(
                <div
                  className="kv-reorder-ghost"
                  style={{ left: `${dragGhost.x}px`, top: `${dragGhost.y}px` }}
                >
                  {dragGhost.label}
                </div>,
                document.body,
              )}
            {!flatView && activeTab === 'projects' && (
            <section key="projects" className="chat-motion-tab-in group/projects px-1 pb-2 pt-1">
                <div className="mt-1.5 space-y-1">
                  {deviceGroups('project', 'before')}
                  {visibleProjects.map((project) => {
                    const active = activeSelectedProject?.id === project.id && (!activeSelectedProject.environmentId || activeSelectedProject.environmentId === directory.owner)
                    const projectGroups = projectConversationMap.get(project.id) ?? []
                    const groupId = groupKey('project', project.id)
                    const collapsedProject = collapsedGroups.has(groupId)
                    const expanded = expandedLists.has(groupId)
                    const previewConversations = flattenForkGroups(
                      expanded ? projectGroups : projectGroups.slice(0, PROJECT_PREVIEW_LIMIT),
                    )
                    const isDragging = projectDrag.draggingId === project.id
                    return (
                      <div
                        key={groupId}
                        data-reorder-id={project.id}
                        className={`kv-sidebar-group${isDragging ? ' is-dragging' : ''}`}
                      >
                        <div
                          onPointerDown={(e) => projectDrag.startDrag(e, project.id)}
                          className={`kv-sidebar-group-row group relative flex min-w-0 items-center rounded-lg ${
                            active
                              ? 'is-active bg-[var(--theme-surface-active)]'
                              : 'hover:bg-[var(--theme-surface-hover)]'
                          }`}
                        >
                          <button
                            type="button"
                            onClick={() => {
                              setCollapsedGroups(toggleGroup(groupId))
                            }}
                            className={`flex min-w-0 flex-1 items-center gap-1.5 px-2 py-1 text-left text-[13px] ${
                              active
                                ? 'font-semibold text-neutral-900'
                                : 'font-medium text-neutral-600'
                            }`}
                            title={
                              activeDevice && directory.hosts.length > 1
                                ? `${(collapsedProject ? t.chatExpandNamed : t.chatCollapseNamed).replace('{name}', project.name)} · ${activeDevice.label}`
                                : (collapsedProject ? t.chatExpandNamed : t.chatCollapseNamed).replace('{name}', project.name)
                            }
                            aria-expanded={!collapsedProject}
                          >
                            {/* 文件夹开合即展开状态，不另画箭头；多设备时在文件夹右下角显示对应设备色点 */}
                            <span className="relative inline-flex shrink-0 items-center justify-center">
                              <Folder
                                open={!collapsedProject}
                                size={15}
                                className="shrink-0 text-neutral-500"
                              />
                              <ProjectEnvironmentBadge project={project} />
                            </span>
                            <span className={`min-w-0 truncate group-hover:mr-14 group-focus-within:mr-14 ${projectMenuState?.projectId === project.id ? 'mr-14' : ''}`}>
                              {project.name}
                            </span>
                          </button>
                          <div className={`absolute right-1 flex items-center transition-opacity group-hover:opacity-100 group-focus-within:opacity-100 ${projectMenuState?.projectId === project.id ? '' : 'opacity-0'}`}>
                            <IconButton
                              size="sm"
                              data-no-drag
                              onClick={(e) => {
                                e.stopPropagation()
                                openProjectMenu(project.id, e.currentTarget)
                              }}
                              label={t.chatProjectActions}
                            >
                              <MoreHorizontal size={15} />
                            </IconButton>
                            <IconButton
                              size="sm"
                              onClick={(e) => {
                                e.stopPropagation()
                                setCollapsedGroups((previous) => {
                                  const next = new Set(previous)
                                  next.delete(groupId)
                                  return next
                                })
                                onSelectProject(project)
                              }}
                              label={t.chatNewChat}
                            >
                              <SquarePen size={15} strokeWidth={1.75} />
                            </IconButton>
                          </div>
                        </div>

                      {!collapsedProject && previewConversations.length > 0 && (
                        <ConversationList
                          conversations={previewConversations}
                          reorder={conversationReorderFor(project.id)}
                          currentConversationId={sidebarConversationId}
                          generatingConversationIds={effectiveGeneratingConversationIds}
                          waitingConversations={waitingConversations}
                          titleGeneratingConversationIds={titleGeneratingIds}
                          conversationRunMarks={conversationRunMarks}
                          scheduledTaskNamesByConversation={scheduledTaskNamesByConversation}
                          projects={projects}
                          sets={sets}
                          lang={lang}
                          compact
                          showAssistantName={false}
                          onSelectConversation={(id, conversation) => {
                            onSelectConversation(id, conversation, { project, set: null })
                          }}
                          onOpenInPopout={onOpenInPopout}
                          onRenameConversation={handleRenameConversation}
                          onRegenerateConversationTitle={handleRegenerateConversationTitle}
                          onTogglePinConversation={handleTogglePinConversation}
                          onArchiveConversation={handleArchiveConversation}
                          onExportConversation={handleExportConversation}
                          onDeleteConversation={handleDeleteConversation}
                          onMoveConversationToProject={handleMoveConversationToProject}
                          onMoveConversationToSet={handleMoveConversationToSet}
                        />
                      )}

                      {!collapsedProject && projectGroups.length > PROJECT_PREVIEW_LIMIT && (
                        <button
                          type="button"
                          onClick={() => {
                            setExpandedLists(toggleGroup(groupId))
                          }}
                          className="ml-5 rounded-md px-1.5 py-0.5 text-left text-[13px] font-medium text-neutral-400 transition-colors hover:bg-[var(--theme-surface-hover)] hover:text-neutral-600 dark:text-neutral-500"
                        >
                          {expanded ? t.chatShowLess : t.chatShowMore}
                        </button>
                      )}
                      </div>
                    )
                  })}
                  {deviceGroups('project', 'after')}
                </div>
            </section>
            )}

            {!flatView && activeTab === 'sets' && (
            <section key="sets" className="chat-motion-tab-in group/sets px-1 pb-2 pt-1">
                <div className="mt-1.5 space-y-1">
                  {deviceGroups('set', 'before')}
                  {setGroupIds.length === 0 ? (
                    <button
                      type="button"
                      onClick={openCreateSetDialog}
                      className="flex w-full items-center gap-1.5 rounded-lg px-2 py-1 text-left text-[13px] text-neutral-400 transition-colors hover:bg-[var(--theme-surface-hover)] hover:text-neutral-600 dark:text-neutral-500"
                    >
                      <Plus size={14} strokeWidth={2} className="shrink-0" />
                      {t.chatNewSet}
                    </button>
                  ) : (
                    !showingSummary && sets.map((set) => {
                      const active = activeSelectedSet?.id === set.id && (!activeSelectedSet.environmentId || activeSelectedSet.environmentId === directory.owner)
                      const setGroups = setConversationMap.get(set.id) ?? []
                      const groupId = groupKey('set', set.id)
                      const collapsedSet = collapsedGroups.has(groupId)
                      const expanded = expandedLists.has(groupId)
                      const previewConversations = flattenForkGroups(
                        expanded ? setGroups : setGroups.slice(0, PROJECT_PREVIEW_LIMIT),
                      )
                      const isDragging = setDrag.draggingId === set.id
                      return (
                        <div
                          key={groupId}
                          data-reorder-id={set.id}
                          className={`kv-sidebar-group${isDragging ? ' is-dragging' : ''}`}
                        >
                          <div
                            onPointerDown={(e) => setDrag.startDrag(e, set.id)}
                            className={`kv-sidebar-group-row group relative flex min-w-0 items-center rounded-lg ${
                              active
                                ? 'is-active bg-[var(--theme-surface-active)]'
                                : 'hover:bg-[var(--theme-surface-hover)]'
                            }`}
                          >
                            <button
                              type="button"
                              onClick={() => {
                                setCollapsedGroups(toggleGroup(groupId))
                              }}
                              className={`flex min-w-0 flex-1 items-center gap-1.5 px-2 py-1 text-left text-[13px] ${
                                active
                                  ? 'font-semibold text-neutral-900'
                                  : 'font-medium text-neutral-600'
                              }`}
                              title={
                                activeDevice && directory.hosts.length > 1
                                  ? `${(collapsedSet ? t.chatExpandNamed : t.chatCollapseNamed).replace('{name}', set.name)} · ${activeDevice.label}`
                                  : (collapsedSet ? t.chatExpandNamed : t.chatCollapseNamed).replace('{name}', set.name)
                              }
                              aria-expanded={!collapsedSet}
                            >
                              <ChevronRight
                                size={13}
                                strokeWidth={2}
                                className={`shrink-0 text-neutral-400 transition-transform dark:text-neutral-500 ${
                                  collapsedSet ? '' : 'rotate-90'
                                }`}
                              />
                              <span className="relative inline-flex shrink-0 items-center justify-center">
                                <Layers
                                  size={15}
                                  strokeWidth={1.75}
                                  className={`shrink-0 ${set.color ? '' : 'text-neutral-500'}`}
                                  style={set.color ? { color: set.color } : undefined}
                                />
                                <ProjectEnvironmentBadge project={{ id: `set-${set.id}` }} />
                              </span>
                              <span className={`min-w-0 truncate group-hover:mr-14 group-focus-within:mr-14 ${setMenuState?.setId === set.id ? 'mr-14' : ''}`}>{set.name}</span>
                            </button>
                            <div className={`absolute right-1 flex items-center transition-opacity group-hover:opacity-100 group-focus-within:opacity-100 ${setMenuState?.setId === set.id ? '' : 'opacity-0'}`}>
                              <IconButton
                                size="sm"
                                data-no-drag
                                onClick={(e) => {
                                  e.stopPropagation()
                                  openSetMenu(set.id, e.currentTarget)
                                }}
                                label={t.chatSetActions}
                              >
                                <MoreHorizontal size={15} />
                              </IconButton>
                              <IconButton
                                size="sm"
                                onClick={(e) => {
                                  e.stopPropagation()
                                  setCollapsedGroups((previous) => {
                                    const next = new Set(previous)
                                    next.delete(groupId)
                                    return next
                                  })
                                  onSelectSet(set)
                                }}
                                label={t.chatNewChatInSet}
                              >
                                <SquarePen size={15} strokeWidth={1.75} />
                              </IconButton>
                            </div>
                          </div>

                          {!collapsedSet && previewConversations.length > 0 && (
                            <ConversationList
                              conversations={previewConversations}
                              reorder={conversationReorderFor(set.id)}
                              currentConversationId={sidebarConversationId}
                              generatingConversationIds={effectiveGeneratingConversationIds}
                              waitingConversations={waitingConversations}
                              titleGeneratingConversationIds={titleGeneratingIds}
                              conversationRunMarks={conversationRunMarks}
                              scheduledTaskNamesByConversation={scheduledTaskNamesByConversation}
                              projects={projects}
                              sets={sets}
                              lang={lang}
                              compact
                              showAssistantName={false}
                              onSelectConversation={(id, conversation) => {
                                onSelectConversation(id, conversation, { project: null, set })
                              }}
                              onOpenInPopout={onOpenInPopout}
                              onRenameConversation={handleRenameConversation}
                              onRegenerateConversationTitle={handleRegenerateConversationTitle}
                              onTogglePinConversation={handleTogglePinConversation}
                              onArchiveConversation={handleArchiveConversation}
                              onExportConversation={handleExportConversation}
                              onDeleteConversation={handleDeleteConversation}
                              onMoveConversationToProject={handleMoveConversationToProject}
                              onMoveConversationToSet={handleMoveConversationToSet}
                            />
                          )}

                          {!collapsedSet && setGroups.length > PROJECT_PREVIEW_LIMIT && (
                            <button
                              type="button"
                              onClick={() => {
                                setExpandedLists(toggleGroup(groupId))
                              }}
                              className="ml-5 rounded-md px-1.5 py-0.5 text-left text-[13px] font-medium text-neutral-400 transition-colors hover:bg-[var(--theme-surface-hover)] hover:text-neutral-600 dark:text-neutral-500"
                            >
                              {expanded ? t.chatShowLess : t.chatShowMore}
                            </button>
                          )}
                        </div>
                      )
                    })
                  )}
                  {deviceGroups('set', 'after')}
                </div>
            </section>
            )}

            {(flatView || activeTab === 'conversations') && (
            <section key="conversations" className="chat-motion-tab-in group/conversations px-1 pb-5 pt-1">
              {sectionMenuAnchor && (
                <ChatSectionMenu
                  anchor={sectionMenuAnchor}
                  hasConversations={clearableConversationCount > 0}
                  flatView={flatView}
                  onToggleView={toggleSidebarView}
                  recentHidesProjects={recentHidesProjects}
                  onToggleRecentHidesProjects={toggleRecentHidesProjects}
                  recentHidesSets={recentHidesSets}
                  onToggleRecentHidesSets={toggleRecentHidesSets}
                  onClearAll={() => void handleClearAllConversations()}
                  onClose={() => setSectionMenuAnchor(null)}
                  triggerRef={sectionMenuButtonRef}
                />
              )}

              {listedConversations.length > 0 || listedDeviceThreads.length > 0 ? (
                <div className="mt-1.5">
                    <ConversationList
                      activeDevice={activeDevice}
                      conversations={listedConversations}
                      deviceThreads={listedDeviceThreads}
                      onNavigateDevice={onNavigateDevice}
                      cardLayout={flatView}
                      currentConversationId={sidebarConversationId}
                      generatingConversationIds={effectiveGeneratingConversationIds}
                      waitingConversations={waitingConversations}
                      titleGeneratingConversationIds={titleGeneratingIds}
                      conversationRunMarks={conversationRunMarks}
                      scheduledTaskNamesByConversation={scheduledTaskNamesByConversation}
                      projects={projects}
                      sets={sets}
                      lang={lang}
                      compact
                      showAssistantName={false}
                      showFolderLabel
                      groupPinned
                      onSelectConversation={(id, conversation) => {
                        const setId = conversation?.set_id ?? conversation?.setId
                        onSelectConversation(id, conversation, flatView && conversation ? {
                          project: findConversationProject(conversation, projects) ?? null,
                          set: sets.find(set => set.id === setId) ?? null,
                        } : { project: null, set: null })
                      }}
                      onOpenInPopout={onOpenInPopout}
                      onRenameConversation={handleRenameConversation}
                      onRegenerateConversationTitle={handleRegenerateConversationTitle}
                      onTogglePinConversation={handleTogglePinConversation}
                      onArchiveConversation={handleArchiveConversation}
                      onExportConversation={handleExportConversation}
                      onDeleteConversation={handleDeleteConversation}
                      onMoveConversationToProject={handleMoveConversationToProject}
                      onMoveConversationToSet={handleMoveConversationToSet}
                    />
                </div>
              ) : flatView ? (
                <p className="px-2.5 py-4 text-xs text-neutral-400" role="status">{t.chatSidebarEmpty}</p>
              ) : null}
            </section>
            )}
            </div>
          </>
        )}
      </div>

      <SidebarUserFooter
        profile={userProfile}
        lang={lang}
        settingsActive={settingsActive}
        onOpenSettings={onOpenSettings}
        onSelectLang={onSelectLang}
        onOpenUsage={onOpenUsage}
      />

      {projectMenuState && menuProject && (
        <ProjectContextMenu
          anchor={projectMenuState.anchor}
          hasRootFolder={Boolean((menuProject.root_path ?? menuProject.rootPath ?? '').trim())}
          onRename={() => {
            setDialogProject(menuProject)
            setProjectError('')
          }}
          onOpenFolder={() => void handleOpenProjectFolder(menuProject)}
          onImportFromCli={() => setImportProject(menuProject)}
          onDelete={() => void handleDeleteProject(menuProject)}
          onClose={() => setProjectMenuState(null)}
        />
      )}

      {importProject && (
        <CliImportDialog
          project={importProject}
          onClose={() => setImportProject(null)}
          onOpenConversation={(conversationId) => onSelectConversation(conversationId)}
          onImported={(conversationIds) => {
            void loadSidebarData({ silent: true })
            // 导入多条时跳到第一条——总得落到某一条上，第一条是列表里最新的那个。
            if (conversationIds[0]) onSelectConversation(conversationIds[0])
          }}
        />
      )}

      {dialogProject === null && (
        <ProjectCreateDialog
          saving={projectSaving}
          error={projectError}
          onCreate={(request) => void handleCreateProject(request)}
          onClose={() => setDialogProject(undefined)}
        />
      )}
      {dialogProject && (
        <ProjectDialog
          project={dialogProject}
          saving={projectSaving}
          error={projectError}
          onSave={(name, rootPath) => void handleUpdateProject(dialogProject, name, rootPath)}
          onClose={() => setDialogProject(undefined)}
        />
      )}

      {setMenuState && menuSet && (
        <SetContextMenu
          anchor={setMenuState.anchor}
          onRename={() => {
            setDialogSet(menuSet)
            setSetDialogError('')
          }}
          onDelete={() => void handleDeleteSet(menuSet)}
          onClose={() => setSetMenuState(null)}
        />
      )}

      {dialogSet !== undefined && (
        <SetDialog
          set={dialogSet}
          assistants={assistants}
          saving={setDialogSaving}
          error={setDialogError}
          onSave={(name, systemPrompt, defaultAssistantId, color) =>
            void handleSaveSet(name, systemPrompt, defaultAssistantId, color)
          }
          onClose={() => setDialogSet(undefined)}
        />
      )}
    </aside>

    {searchOpen && (
      <ConversationSearchDialog
        devices={directory.devices}
        allDeviceIds={deviceOrder}
        onNavigateDevice={onNavigateDevice}
        conversations={visibleConversations}
        currentConversationId={activeCurrentConversationId}
        generatingConversationIds={effectiveGeneratingConversationIds}
        waitingConversations={waitingConversations}
        conversationRunMarks={conversationRunMarks}
        scheduledTaskNamesByConversation={scheduledTaskNamesByConversation}
        selectedProject={activeSelectedProject}
        selectedSet={activeSelectedSet}
        projects={projects}
        sets={sets}
        bots={bots}
        onSelectConversation={onSelectConversation}
        onOpenInPopout={onOpenInPopout}
        onOpenSessionLibrary={openSessionLibraryFromSearch}
        onSidebarMutated={() => void loadSidebarData({ silent: true })}
        onClose={closeSearch}
      />
    )}
    </>
  )
})
