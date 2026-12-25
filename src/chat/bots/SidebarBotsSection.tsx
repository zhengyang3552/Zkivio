import { memo, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import {
  Bot,
  Brain,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  Clock,
  FolderOpen,
  ListTodo,
  MessagesSquare,
  MoreHorizontal,
  Pause,
  Pencil,
  Play,
  Plus,
  Settings2,
  SquarePen,
  Trash2,
  Users,
} from 'lucide-react'
import { api } from '../../api/tauri'
import { isBotGroupSeatConversationId, type BotCreatedResult, type BotGroupRoom, type BotSummary } from '../../api/botContracts'
import { IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import type { Lang } from '../../components/i18n'
import { applyIdOrder, moveIdToIndex } from '../../utils/pointerReorder'
import { useInsertionReorder } from '../../utils/insertionReorder'
import { ConversationList, type SidebarWaitKind } from '../ConversationList'
import type { ConversationMenuAnchor } from '../ConversationContextMenu'
import type { ConversationSelectionScope } from '../Sidebar'
import { applyConversationPins, withPinAt, type ConversationPin } from '../conversationPins'
import { ChatDockTabContext } from '../dock/dockPreview'
import type { DockTab } from '../dock/RightDock'
import type { ConversationRunMark } from '../hooks/useConversationRunMarks'
import { isChatWindowViewing } from '../notificationView'
import type { ConversationListItem } from '../types'
import { useClampedMenuPosition } from '../useClampedMenuPosition'
import { useCloseAnimation } from '../useCloseAnimation'
import { DeviceThreadLink, type NavigateDevice } from '../devices/SidebarDevices'
import { environmentView } from '../../api/environmentView'
import type { BotEndpoint } from './crossDeviceDelivery'
import { botCommands, scopedEntityKey } from '../../environment-runtime/public/index'
import { useSidebarDisclosure, type SidebarDirectory } from '../devices/useSidebarDevices'
import { sidebarBotRows, type SidebarBotRow } from './sidebarBotRows'
import { botGroupHash, getRouteBotGroup, setHash } from '../chatRoutes'
import { BotAvatar } from './BotAvatar'
import { BotGroupAvatar } from './group/BotGroupAvatar'
import { BotGroupModal } from './group/BotGroupModal'
import { NewBotModal } from './NewBotModal'
import {
  botErrorMessage,
  confirmAndDeleteBot,
  confirmAndDeleteBotGroup,
  isPendingBotsSnapshot,
  markBotActivitySeen,
  refreshBotsSnapshot,
  setBotsSnapshotLocal,
  useBotsSnapshot,
} from './botsStore'

const EMPTY_PROJECTS: never[] = []
const EMPTY_SETS: never[] = []
const NOOP_ASYNC = async () => {}
const TOPIC_PREVIEW_LIMIT = 5
const BOTS_COLLAPSED_STORAGE_KEY = 'kivio-chat-sidebar-bots-collapsed'

function partitionPinnedFirst(conversations: ConversationListItem[]): ConversationListItem[] {
  const pinned: ConversationListItem[] = []
  const rest: ConversationListItem[] = []
  for (const item of conversations) {
    if (item.pinned) pinned.push(item)
    else rest.push(item)
  }
  return pinned.length === 0 ? conversations : [...pinned, ...rest]
}

function getRememberedBotsCollapsed(): boolean {
  try {
    return window.localStorage?.getItem(BOTS_COLLAPSED_STORAGE_KEY) === '1'
  } catch {
    return false
  }
}

function rememberBotsCollapsed(collapsed: boolean) {
  try {
    window.localStorage?.setItem(BOTS_COLLAPSED_STORAGE_KEY, collapsed ? '1' : '0')
  } catch {
    // ignore storage errors
  }
}

function BotContextMenu({
  bot,
  anchor,
  lang,
  onCollaborate,
  onOpenHome,
  onRename,
  onNewTopic,
  onOpenDockTab,
  onTogglePause,
  onOpenFolder,
  onDelete,
  onClose: onCloseProp,
}: {
  bot: SidebarBotRow['bot']
  anchor: ConversationMenuAnchor
  lang: Lang
  onCollaborate?: () => void
  onOpenHome: () => void
  onRename: () => void
  onNewTopic: () => void
  onOpenDockTab: (tab: 'bot_items' | 'bot_memory' | 'bot_settings') => void
  onTogglePause: () => void
  onOpenFolder?: () => void
  onDelete: () => void
  onClose: () => void
}) {
  const zh = lang === 'zh'
  const menuRef = useRef<HTMLDivElement>(null)
  const pos = useClampedMenuPosition(menuRef, anchor)
  const { closing, startClose, onAnimationEnd } = useCloseAnimation(onCloseProp)
  const onClose = startClose

  useEffect(() => {
    const onPointerDown = (e: MouseEvent) => {
      const target = e.target as Node
      if (menuRef.current?.contains(target)) return
      onClose()
    }
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose()
    }
    window.addEventListener('mousedown', onPointerDown)
    window.addEventListener('keydown', onKeyDown)
    return () => {
      window.removeEventListener('mousedown', onPointerDown)
      window.removeEventListener('keydown', onKeyDown)
    }
  }, [onClose])

  return createPortal(
    <div
      ref={menuRef}
      className={`kv-menu ${closing ? 'chat-motion-popover-out' : 'chat-motion-popover chat-motion-menu-cascade'} fixed z-[200] min-w-[188px]`}
      style={{ left: pos.left, top: pos.top }}
      role="menu"
      onAnimationEnd={onAnimationEnd}
    >
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onOpenHome()
          onClose()
        }}
      >
        <SquarePen strokeWidth={1.75} />
        {zh ? '打开主对话' : 'Open Home Chat'}
      </button>
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onRename()
          onClose()
        }}
      >
        <Pencil strokeWidth={1.75} />
        {zh ? '重命名' : 'Rename'}
      </button>
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onNewTopic()
          onClose()
        }}
      >
        <Plus strokeWidth={1.75} />
        {zh ? '新建子话题' : 'New Topic Chat'}
      </button>
      {onCollaborate && (
        <button type="button" role="menuitem" className="kv-menu-item" onClick={() => {
          onClose()
          onCollaborate()
        }}>
          <MessagesSquare strokeWidth={1.75} />
          {zh ? '跨设备协作' : 'Collaborate across devices'}
        </button>
      )}
      <div className="my-1 border-t border-[var(--theme-surface-border)]" />
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onOpenDockTab('bot_items')
          onClose()
        }}
      >
        <ListTodo strokeWidth={1.75} />
        {zh ? '事项看板' : 'Items Board'}
        {bot.needsYouCount > 0 && (
          <span className="ml-auto rounded-full bg-amber-500/15 px-1.5 py-0.5 text-[11px] font-semibold text-amber-700 dark:text-amber-300">
            {bot.needsYouCount}
          </span>
        )}
      </button>
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onOpenDockTab('bot_memory')
          onClose()
        }}
      >
        <Brain strokeWidth={1.75} />
        {zh ? '记忆与灵魂' : 'Soul & Memory'}
      </button>
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onOpenDockTab('bot_settings')
          onClose()
        }}
      >
        <Settings2 strokeWidth={1.75} />
        {zh ? 'Bot 设置' : 'Bot Settings'}
      </button>
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onTogglePause()
          onClose()
        }}
      >
        {bot.paused ? <Play strokeWidth={1.75} /> : <Pause strokeWidth={1.75} />}
        {bot.paused ? (zh ? '恢复运行' : 'Resume Bot') : zh ? '暂停此 Bot' : 'Pause Bot'}
      </button>
      {onOpenFolder && <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onOpenFolder()
          onClose()
        }}
      >
        <FolderOpen strokeWidth={1.75} />
        {zh ? '打开家目录' : 'Open Home Folder'}
      </button>}
      <div className="my-1 border-t border-[var(--theme-surface-border)]" />
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item kv-menu-item--danger"
        onClick={() => {
          onDelete()
          onClose()
        }}
      >
        <Trash2 strokeWidth={1.75} />
        {zh ? '删除 Bot…' : 'Delete Bot…'}
      </button>
    </div>,
    document.body,
  )
}

function BotNewMenu({
  anchor,
  triggerEl,
  lang,
  onNewBot,
  onNewGroup,
  onClose: onCloseProp,
}: {
  anchor: ConversationMenuAnchor
  triggerEl: HTMLElement | null
  lang: Lang
  onNewBot: () => void
  onNewGroup: () => void
  onClose: () => void
}) {
  const zh = lang === 'zh'
  const menuRef = useRef<HTMLDivElement>(null)
  const pos = useClampedMenuPosition(menuRef, anchor)
  const { closing, startClose, onAnimationEnd } = useCloseAnimation(onCloseProp)
  const onClose = startClose

  useEffect(() => {
    const onPointerDown = (e: MouseEvent) => {
      const target = e.target as Node
      if (menuRef.current?.contains(target)) return
      if (triggerEl?.contains(target)) return
      onClose()
    }
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose()
    }
    window.addEventListener('mousedown', onPointerDown)
    window.addEventListener('keydown', onKeyDown)
    return () => {
      window.removeEventListener('mousedown', onPointerDown)
      window.removeEventListener('keydown', onKeyDown)
    }
  }, [onClose, triggerEl])

  return createPortal(
    <div
      ref={menuRef}
      className={`kv-menu ${closing ? 'chat-motion-popover-out' : 'chat-motion-popover chat-motion-menu-cascade'} fixed z-[200] min-w-[164px]`}
      style={{ left: pos.left, top: pos.top }}
      role="menu"
      onAnimationEnd={onAnimationEnd}
    >
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onNewBot()
          onClose()
        }}
      >
        <Bot strokeWidth={1.75} />
        {zh ? '新建 Bot' : 'New Bot'}
      </button>
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onNewGroup()
          onClose()
        }}
      >
        <Users strokeWidth={1.75} />
        {zh ? '新建群聊' : 'New Bot Group'}
      </button>
    </div>,
    document.body,
  )
}

function BotGroupContextMenu({
  anchor,
  lang,
  onOpenRoom,
  onNewThread,
  onManage,
  onRename,
  onDelete,
  onClose: onCloseProp,
}: {
  anchor: ConversationMenuAnchor
  lang: Lang
  onOpenRoom: () => void
  onNewThread: () => void
  onManage: () => void
  onRename: () => void
  onDelete: () => void
  onClose: () => void
}) {
  const zh = lang === 'zh'
  const menuRef = useRef<HTMLDivElement>(null)
  const pos = useClampedMenuPosition(menuRef, anchor)
  const { closing, startClose, onAnimationEnd } = useCloseAnimation(onCloseProp)
  const onClose = startClose

  useEffect(() => {
    const onPointerDown = (e: MouseEvent) => {
      const target = e.target as Node
      if (menuRef.current?.contains(target)) return
      onClose()
    }
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose()
    }
    window.addEventListener('mousedown', onPointerDown)
    window.addEventListener('keydown', onKeyDown)
    return () => {
      window.removeEventListener('mousedown', onPointerDown)
      window.removeEventListener('keydown', onKeyDown)
    }
  }, [onClose])

  return createPortal(
    <div
      ref={menuRef}
      className={`kv-menu ${closing ? 'chat-motion-popover-out' : 'chat-motion-popover chat-motion-menu-cascade'} fixed z-[200] min-w-[188px]`}
      style={{ left: pos.left, top: pos.top }}
      role="menu"
      onAnimationEnd={onAnimationEnd}
    >
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onOpenRoom()
          onClose()
        }}
      >
        <MessagesSquare strokeWidth={1.75} />
        {zh ? '打开群聊主房间' : 'Open Group Room'}
      </button>
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onNewThread()
          onClose()
        }}
      >
        <Plus strokeWidth={1.75} />
        {zh ? '新建群子话题' : 'New Group Thread'}
      </button>
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onManage()
          onClose()
        }}
      >
        <Users strokeWidth={1.75} />
        {zh ? '成员与群聊设置' : 'Members & Settings'}
      </button>
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onRename()
          onClose()
        }}
      >
        <Pencil strokeWidth={1.75} />
        {zh ? '重命名' : 'Rename'}
      </button>
      <div className="my-1 border-t border-[var(--theme-surface-border)]" />
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item kv-menu-item--danger"
        onClick={() => {
          onDelete()
          onClose()
        }}
      >
        <Trash2 strokeWidth={1.75} />
        {zh ? '删除群聊…' : 'Delete Group…'}
      </button>
    </div>,
    document.body,
  )
}

export interface SidebarBotsSectionProps {
  onCollaborate?: (bot: BotEndpoint) => void
  directory?: SidebarDirectory
  onNavigateDevice?: NavigateDevice
  lang: Lang
  conversations: ConversationListItem[]
  conversationPins: Record<string, ConversationPin[]>
  onSaveConversationPins: (groupId: string, nextPins: ConversationPin[]) => void
  currentConversationId?: string
  generatingConversationIds?: ReadonlySet<string>
  waitingConversations?: ReadonlyMap<string, SidebarWaitKind>
  titleGeneratingConversationIds?: ReadonlySet<string>
  conversationRunMarks?: ReadonlyMap<string, ConversationRunMark>
  scheduledTaskNamesByConversation?: ReadonlyMap<string, string[]>
  onSelectConversation: (
    id: string,
    conversation?: ConversationListItem,
    scope?: ConversationSelectionScope,
  ) => void
  onOpenInPopout?: (conversationId: string) => void | Promise<void>
  onRenameConversation: (id: string, title: string) => Promise<void>
  onRegenerateConversationTitle: (id: string, title?: string) => Promise<void>
  onTogglePinConversation: (id: string, pinned: boolean) => Promise<void>
  onArchiveConversation: (id: string) => Promise<void>
  onExportConversation: (id: string, title: string) => Promise<void>
  onDeleteConversation: (id: string) => Promise<void>
  onConversationDeleted?: (id: string) => void
  onSidebarMutated: () => void
}

export const SidebarBotsSection = memo(function SidebarBotsSection({
  directory,
  onCollaborate,
  onNavigateDevice,
  lang,
  conversations,
  conversationPins,
  onSaveConversationPins,
  currentConversationId,
  generatingConversationIds = new Set(),
  waitingConversations,
  titleGeneratingConversationIds,
  conversationRunMarks,
  scheduledTaskNamesByConversation,
  onSelectConversation,
  onOpenInPopout,
  onRenameConversation,
  onRegenerateConversationTitle,
  onTogglePinConversation,
  onArchiveConversation,
  onExportConversation,
  onDeleteConversation,
  onConversationDeleted,
  onSidebarMutated,
}: SidebarBotsSectionProps) {
  const zh = lang === 'zh'
  const showDockTab = useContext(ChatDockTabContext)
  const snapshot = useBotsSnapshot()
  const { bots, groupRooms = [] } = snapshot
  const hostId = directory?.owner ?? ''
  const [sectionCollapsed, setSectionCollapsed] = useState(getRememberedBotsCollapsed)
  const [expandedBotIds, setExpandedBotIds] = useSidebarDisclosure('botTopics')
  const [showAllTopicBotIds, setShowAllTopicBotIds] = useSidebarDisclosure('allBotTopics')
  const [expandedGroupIds, setExpandedGroupIds] = useState<Set<string>>(() => new Set())
  const [newBotOpen, setNewBotOpen] = useState(false)
  const [newMenuAnchor, setNewMenuAnchor] = useState<ConversationMenuAnchor | null>(null)
  const newMenuBtnRef = useRef<HTMLButtonElement>(null)
  const [groupModal, setGroupModal] = useState<{ open: boolean; room: BotGroupRoom | null }>({
    open: false,
    room: null,
  })
  const [groupMenuState, setGroupMenuState] = useState<{
    groupId: string
    anchor: ConversationMenuAnchor
  } | null>(null)
  const [renamingGroupId, setRenamingGroupId] = useState<string | null>(null)
  const [groupRenameDraft, setGroupRenameDraft] = useState('')
  const groupRenameInputRef = useRef<HTMLInputElement>(null)
  const [activeGroupRoute, setActiveGroupRoute] = useState(() => getRouteBotGroup())
  const [menuState, setMenuState] = useState<{ key: string; anchor: ConversationMenuAnchor } | null>(null)
  const [renamingKey, setRenamingKey] = useState<string | null>(null)
  const [renameDraft, setRenameDraft] = useState('')
  const renameInputRef = useRef<HTMLInputElement>(null)
  const listRef = useRef<HTMLDivElement>(null)
  const dockRef = useRef<HTMLDivElement>(null)
  const [dockWidth, setDockWidth] = useState(0)

  const botIds = useMemo(() => bots.map((b) => b.id), [bots])
  const botById = useMemo(() => new Map(bots.map((b) => [b.id, b])), [bots])
  const groupIds = useMemo(() => groupRooms.map((g) => g.id), [groupRooms])

  useEffect(() => {
    const syncGroupRoute = () => setActiveGroupRoute(getRouteBotGroup())
    window.addEventListener('hashchange', syncGroupRoute)
    return () => window.removeEventListener('hashchange', syncGroupRoute)
  }, [])

  useEffect(() => {
    if (activeGroupRoute?.groupId && activeGroupRoute.threadId) {
      setExpandedGroupIds((prev) => {
        if (prev.has(activeGroupRoute.groupId)) return prev
        const next = new Set(prev)
        next.add(activeGroupRoute.groupId)
        return next
      })
    }
  }, [activeGroupRoute?.groupId, activeGroupRoute?.threadId])

  useEffect(() => {
    if (renamingGroupId) {
      window.setTimeout(() => {
        groupRenameInputRef.current?.focus()
        groupRenameInputRef.current?.select()
      }, 15)
    }
  }, [renamingGroupId])

  const groupDrag = useInsertionReorder({
    listRef,
    rowSelector: '.kv-bot-group-sidebar-item',
    onDrop: (id, toIndex) => {
      const nextIds = moveIdToIndex(groupIds, id, toIndex)
      setBotsSnapshotLocal({
        bots,
        groupRooms: applyIdOrder(groupRooms, nextIds),
      })
      void api.botGroupRoomsReorder(nextIds).catch((err) => {
        notifyError(botErrorMessage(err))
        void refreshBotsSnapshot()
      })
    },
  })

  const botDrag = useInsertionReorder({
    listRef,
    rowSelector: '.kv-bot-sidebar-group',
    onDrop: (id, toIndex) => {
      const nextIds = moveIdToIndex(botIds, id, toIndex)
      setBotsSnapshotLocal({ bots: applyIdOrder(bots, nextIds) })
      void api.botsReorder(nextIds).catch((err) => {
        notifyError(botErrorMessage(err))
        void refreshBotsSnapshot()
      })
    },
  })

  const topicDrag = useInsertionReorder({
    listRef,
    rowSelector: '[data-reorder-conv]',
    onDrop: (id, toIndex, groupId) => {
      if (!groupId) return
      const nextPins = withPinAt(conversationPins[groupId] ?? [], id, toIndex)
      onSaveConversationPins(groupId, nextPins)
    },
  })

  const topicReorderFor = useCallback(
    (botId: string) => ({
      scopeId: `bot:${botId}`,
      draggingId: topicDrag.draggingId,
      startDrag: topicDrag.startDrag,
    }),
    [topicDrag.draggingId, topicDrag.startDrag],
  )

  const topicsByBot = useMemo(() => {
    const map = new Map<string, ConversationListItem[]>()
    for (const bot of bots) {
      const raw = conversations.filter((conv) => {
        const bId = conv.bot_id ?? conv.botId ?? null
        return bId === bot.id && conv.id !== bot.homeConversationId && !isBotGroupSeatConversationId(conv.id)
      })
      const pinScope = `bot:${bot.id}`
      map.set(
        bot.id,
        partitionPinnedFirst(applyConversationPins(raw, conversationPins[pinScope] ?? [])),
      )
    }
    return map
  }, [bots, conversationPins, conversations])

  const syncViewedBotActivity = useCallback(() => {
    if (!currentConversationId || !isChatWindowViewing()) return
    const activeConv = conversations.find((c) => c.id === currentConversationId)
    const activeBotId = activeConv?.bot_id ?? activeConv?.botId ?? null
    const owner = bots.find(
      (b) => b.id === activeBotId || b.homeConversationId === currentConversationId,
    )
    if (owner?.unseenItemActivity) {
      markBotActivitySeen(owner.id, owner.itemsLastEventId)
    }
  }, [bots, conversations, currentConversationId])

  useEffect(() => {
    syncViewedBotActivity()
  }, [syncViewedBotActivity])

  useEffect(() => {
    window.addEventListener('focus', syncViewedBotActivity)
    document.addEventListener('visibilitychange', syncViewedBotActivity)
    return () => {
      window.removeEventListener('focus', syncViewedBotActivity)
      document.removeEventListener('visibilitychange', syncViewedBotActivity)
    }
  }, [syncViewedBotActivity])

  useEffect(() => {
    if (!currentConversationId) return
    const activeConv = conversations.find((c) => c.id === currentConversationId)
    const activeBotId = activeConv?.bot_id ?? activeConv?.botId ?? null
    if (!activeBotId) return
    const owner = bots.find((b) => b.id === activeBotId)
    if (owner && owner.homeConversationId !== currentConversationId) {
      setExpandedBotIds((prev) => {
        if (prev.has(scopedEntityKey(hostId, owner.id))) return prev
        const next = new Set(prev)
        next.add(scopedEntityKey(hostId, owner.id))
        return next
      })
    }
  }, [bots, conversations, currentConversationId, hostId, setExpandedBotIds])

  useEffect(() => {
    if (renamingKey) {
      window.setTimeout(() => {
        renameInputRef.current?.focus()
        renameInputRef.current?.select()
      }, 15)
    }
  }, [renamingKey])

  const rows = useMemo(() => sidebarBotRows(snapshot.bots, directory, !isPendingBotsSnapshot(snapshot)), [snapshot, directory])

  const startRenameBot = (row: SidebarBotRow) => {
    setRenamingKey(row.key)
    setRenameDraft(row.bot.name)
  }

  const refreshRow = async (row: SidebarBotRow) => {
    directory?.refresh()
    if (row.editable) {
      await refreshBotsSnapshot()
      onSidebarMutated()
    }
  }

  const updateBot = async (row: SidebarBotRow, patch: { name: string } | { paused: boolean }) => {
    try {
      if (row.environmentId) await botCommands(row.environmentId, row.bot.id).update(patch)
      else await api.botsUpdate(row.bot.id, patch)
      await refreshRow(row)
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  const commitRenameBot = (row: SidebarBotRow) => {
    const name = renameDraft.trim()
    setRenamingKey(null)
    if (name && name !== row.bot.name) void updateBot(row, { name })
  }

  const openBotHome = useCallback(
    async (bot: BotSummary) => {
      try {
        if (bot.unseenItemActivity) {
          markBotActivitySeen(bot.id, bot.itemsLastEventId)
        }
        const topics = topicsByBot.get(bot.id) ?? []
        const homeId = bot.homeConversationId ?? undefined
        const homeConv = homeId ? conversations.find((c) => c.id === homeId) : undefined
        const homeIsUnread =
          (homeId ? conversationRunMarks?.get(homeId) === 'unread' : false)
          || Boolean(homeConv?.triage?.unread)
        if (!homeIsUnread && !expandedBotIds.has(scopedEntityKey(hostId, bot.id))) {
          const unreadTopic = topics.find(
            (t) => conversationRunMarks?.get(t.id) === 'unread' || Boolean(t.triage?.unread),
          )
          if (unreadTopic) {
            setExpandedBotIds((prev) => {
              const next = new Set(prev)
              next.add(scopedEntityKey(hostId, bot.id))
              return next
            })
            onSelectConversation(unreadTopic.id, unreadTopic, { project: null, set: null })
            return
          }
        }
        if (bot.homeConversationId) {
          onSelectConversation(bot.homeConversationId, homeConv, { project: null, set: null })
          return
        }
        const { conversation } = await api.botsOpenHomeChat(bot.id)
        onSidebarMutated()
        onSelectConversation(conversation.id, undefined, { project: null, set: null })
      } catch (err) {
        notifyError(botErrorMessage(err))
      }
    },
    [
      conversationRunMarks,
      conversations,
      expandedBotIds, hostId, setExpandedBotIds,
      onSelectConversation,
      onSidebarMutated,
      topicsByBot,
    ],
  )

  const createBotTopic = async (row: SidebarBotRow) => {
    const origin = environmentView()
    try {
      const { conversation } = row.environmentId
        ? await botCommands(row.environmentId, row.bot.id).createTopic()
        : await api.botsCreateTopicChat(row.bot.id)
      directory?.refresh()
      if (origin !== environmentView()) return
      setExpandedBotIds(prev => new Set(prev).add(row.key))
      if (row.editable) {
        onSidebarMutated()
        onSelectConversation(conversation.id, undefined, { project: null, set: null })
      } else {
        onNavigateDevice?.({ kind: 'conversation', environmentId: row.environmentId, id: conversation.id })
      }
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  const openBotDockSurface = useCallback(
    async (bot: BotSummary, tab: DockTab) => {
      const activeConv = conversations.find((c) => c.id === currentConversationId)
      const alreadyInBot =
        (Boolean(bot.homeConversationId) && currentConversationId === bot.homeConversationId)
        || (activeConv?.bot_id ?? activeConv?.botId) === bot.id
      if (!alreadyInBot) {
        await openBotHome(bot)
      }
      showDockTab?.(tab)
    },
    [conversations, currentConversationId, openBotHome, showDockTab],
  )

  const deleteBot = async (row: SidebarBotRow) => {
    try {
      const { bot } = row
      const remove = row.environmentId ? botCommands(row.environmentId, bot.id).remove : undefined
      if (!await confirmAndDeleteBot(bot, zh, remove)) return
      if (row.editable && currentConversationId) {
        const active = conversations.find(c => c.id === currentConversationId)
        if ((active?.bot_id ?? active?.botId) === bot.id || currentConversationId === bot.homeConversationId) {
          onConversationDeleted?.(currentConversationId)
        }
      }
      await refreshRow(row)
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  const handleBotCreated = useCallback(
    (result: BotCreatedResult, environmentId?: string) => {
      setNewBotOpen(false)
      if (sectionCollapsed) {
        setSectionCollapsed(false)
        rememberBotsCollapsed(false)
      }
      if (environmentId && environmentId !== directory?.owner) {
        directory?.refresh()
        onNavigateDevice?.({ kind: 'bot', environmentId, id: result.bot.id, homeConversationId: result.homeConversation.id })
        return
      }
      void refreshBotsSnapshot()
      onSidebarMutated()
      onSelectConversation(result.homeConversation.id, undefined, { project: null, set: null })
    },
    [directory, onNavigateDevice, onSelectConversation, onSidebarMutated, sectionCollapsed],
  )

  const dragGhost = useMemo(() => {
    if (groupDrag.draggingId && groupDrag.ghostPos) {
      const group = groupRooms.find((g) => g.id === groupDrag.draggingId)
      if (group) return { label: group.name, ...groupDrag.ghostPos }
    }
    if (botDrag.draggingId && botDrag.ghostPos) {
      const bot = bots.find((b) => b.id === botDrag.draggingId)
      if (bot) return { label: bot.name, ...botDrag.ghostPos }
    }
    if (topicDrag.draggingId && topicDrag.ghostPos) {
      const conv = conversations.find((c) => c.id === topicDrag.draggingId)
      if (conv) return { label: conv.title || (zh ? '未命名话题' : 'Untitled'), ...topicDrag.ghostPos }
    }
    return null
  }, [botDrag, bots, conversations, groupDrag, groupRooms, topicDrag, zh])

  const commitRenameGroup = async (group: BotGroupRoom) => {
    const nextName = groupRenameDraft.trim()
    setRenamingGroupId(null)
    if (!nextName || nextName === group.name) return
    try {
      await api.botGroupRoomUpdate({
        groupId: group.id,
        revision: group.revision,
        name: nextName,
      })
      await refreshBotsSnapshot()
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  const createGroupThreadFromSidebar = async (group: BotGroupRoom) => {
    try {
      const res = await api.botGroupThreadCreate(group.id)
      await refreshBotsSnapshot()
      setExpandedGroupIds((prev) => new Set(prev).add(group.id))
      setHash(botGroupHash(group.id, res.thread.id))
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  const deleteGroupFromSidebar = async (group: BotGroupRoom) => {
    try {
      if (!(await confirmAndDeleteBotGroup(group, zh))) return
      await refreshBotsSnapshot()
      if (activeGroupRoute?.groupId === group.id) {
        onConversationDeleted?.(currentConversationId ?? '')
      }
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  const menuGroup = groupMenuState
    ? groupRooms.find((g) => g.id === groupMenuState.groupId)
    : undefined

  const menuRow = menuState ? rows.find(row => row.key === menuState.key && row.ready) : undefined

  const openRow = async (row: SidebarBotRow, botPanel?: 'bot_items' | 'bot_memory' | 'bot_settings') => {
    if (row.editable) return botPanel ? openBotDockSurface(row.editable, botPanel) : openBotHome(row.editable)
    if (!row.ready || !onNavigateDevice) return
    const { bot, environmentId } = row
    const unread = !botPanel && !row.homeUnread && !expandedBotIds.has(row.key)
      ? row.linkedTopics.find(topic => topic.thread.unread) : undefined
    if (unread) return onNavigateDevice({ kind: 'conversation', environmentId, id: unread.thread.id })
    const origin = environmentView()
    try {
      const homeConversationId = bot.homeConversationId ??
        (await botCommands(environmentId, bot.id).openHome()).conversation.id
      if (origin === environmentView()) {
        onNavigateDevice({ kind: 'bot', environmentId, id: bot.id, homeConversationId, ...(botPanel ? { botPanel } : {}) })
      }
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }
  const isRunning = (row: SidebarBotRow) => row.editable
    ? Boolean(row.editable.runningCount)
      || (!!row.bot.homeConversationId && generatingConversationIds.has(row.bot.homeConversationId))
      || (topicsByBot.get(row.bot.id) ?? []).some(c => generatingConversationIds.has(c.id))
    : !!row.running
  const priority = (row: SidebarBotRow) =>
    (!row.bot.paused && row.bot.needsYouCount > 0 ? 100 : 0)
    + (isRunning(row) ? 40 : 0)
    + (!row.bot.paused && row.bot.workingCount > 0 ? 10 : 0)
  const showCollapsedDock = sectionCollapsed && rows.length > 0

  useLayoutEffect(() => {
    if (!showCollapsedDock) return
    const el = dockRef.current
    if (!el) return
    const measure = () => {
      const next = Math.floor(el.getBoundingClientRect().width)
      setDockWidth((prev) => (prev === next ? prev : next))
    }
    measure()
    if (typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(measure)
    observer.observe(el)
    return () => observer.disconnect()
  }, [showCollapsedDock])

  const sortedCollapsedRows = showCollapsedDock
    ? [...rows].sort((a, b) => priority(b) - priority(a))
    : []
  // 26px avatar slot + 2px gap = 28px per slot; overflow count replaces the expand icon so Bots get maximum width.
  const dockSlotCapacity = dockWidth > 0 ? Math.max(2, Math.floor((dockWidth + 2) / 28)) : 6
  const collapsedPreviewBots = sortedCollapsedRows.slice(0, dockSlotCapacity)
  const overflowCollapsedRows = sortedCollapsedRows.slice(collapsedPreviewBots.length)
  const overflowCount = overflowCollapsedRows.length
  const overflowNeedsYou = overflowCollapsedRows.reduce(
    (sum, { bot }) => sum + (bot.paused ? 0 : bot.needsYouCount),
    0,
  )

  const toggleSectionCollapsed = () => {
    const next = !sectionCollapsed
    setSectionCollapsed(next)
    rememberBotsCollapsed(next)
  }

  return (
    <>
      <section
        className="shrink-0"
        aria-label="Bots"
        data-tauri-drag-region="false"
      >
        <div className="flex items-center justify-between gap-1 px-2 py-1.5">
          {showCollapsedDock ? (
            <div
              ref={dockRef}
              className="flex min-w-0 flex-1 items-center gap-0.5 overflow-x-clip py-0.5"
            >
              {collapsedPreviewBots.map((row) => {
                const { bot } = row
                const running = isRunning(row)
                const baseLabel = row.owner ? `${bot.name} · ${row.owner.label}` : bot.name
                const badgeText = bot.needsYouCount > 9 ? '9+' : String(bot.needsYouCount)
                return (
                  <button
                    key={row.key}
                    type="button"
                    title={baseLabel}
                    aria-label={baseLabel}
                    disabled={!row.ready}
                    onClick={() => openRow(row)}
                    className="kv-bot-dock-avatar"
                  >
                    <BotAvatar
                      avatar={bot.avatar}
                      color={bot.color}
                      size={22}
                      roundedFull
                    />
                    {!bot.paused && bot.needsYouCount > 0 && (
                      <span className="kv-bot-avatar-badge" aria-hidden="true">
                        {badgeText}
                      </span>
                    )}
                    {running && (
                      <span
                        className="kv-bot-run-dot"
                        aria-hidden="true"
                      />
                    )}
                  </button>
                )
              })}
            </div>
          ) : (
            <button
              type="button"
              onClick={toggleSectionCollapsed}
              className="kv-bot-ghost-hover flex shrink-0 items-center rounded-md px-1 py-0.5 text-[13px] font-semibold text-[var(--text)]"
              aria-expanded={!sectionCollapsed}
            >
              <span>Bots</span>
            </button>
          )}

          <div className="flex shrink-0 items-center">
            <IconButton
              size="sm"
              label={
                sectionCollapsed
                  ? overflowCount > 0
                    ? (zh ? `展开其余 ${overflowCount} 位 Bots` : `Show ${overflowCount} more Bots`)
                    : (zh ? '展开 Bots 列表' : 'Expand Bots')
                  : (zh ? '收起 Bots 列表' : 'Collapse Bots')
              }
              aria-expanded={!sectionCollapsed}
              onClick={toggleSectionCollapsed}
            >
              {sectionCollapsed ? (
                overflowCount > 0 ? (
                  <span className={`kv-bot-dock-expand-count${overflowNeedsYou > 0 ? ' has-alert' : ''}`}>
                    +{overflowCount}
                  </span>
                ) : (
                  <ChevronDown size={15} strokeWidth={2} />
                )
              ) : (
                <ChevronUp size={15} strokeWidth={2} />
              )}
            </IconButton>
            <IconButton
              ref={newMenuBtnRef}
              size="sm"
              label={zh ? '新建 Bot 或群聊' : 'New Bot or Group'}
              aria-haspopup="menu"
              aria-expanded={Boolean(newMenuAnchor)}
              onClick={(e) => {
                if (newMenuAnchor) {
                  setNewMenuAnchor(null)
                  return
                }
                const rect = e.currentTarget.getBoundingClientRect()
                setNewMenuAnchor({ left: rect.left, top: rect.bottom + 4 })
              }}
            >
              <Plus size={15} strokeWidth={2} />
            </IconButton>
          </div>
        </div>

        {!sectionCollapsed && (
          <div ref={listRef} className="relative space-y-0.5 px-2 pb-1.5">
              {(groupDrag.lineTop ?? botDrag.lineTop ?? topicDrag.lineTop) !== null && (
                <div
                  className="kv-reorder-line"
                  style={{ top: `${groupDrag.lineTop ?? botDrag.lineTop ?? topicDrag.lineTop ?? 0}px` }}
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

              {groupRooms.map((group) => {
                const groupMemberBots = group.members
                  .map((m) => botById.get(m.botId))
                  .filter((b): b is BotSummary => Boolean(b))
                const allSeatConvIds = [
                  ...group.members.map((m) => m.conversationId),
                  ...group.threads.flatMap((t) => t.members.map((m) => m.conversationId)),
                ]
                const isGroupRunning = allSeatConvIds.some((cid) => generatingConversationIds.has(cid))
                const isGroupWaiting = allSeatConvIds.some((cid) => Boolean(waitingConversations?.get(cid)))
                const isMainGroupActive =
                  activeGroupRoute?.groupId === group.id && !activeGroupRoute.threadId
                const isGroupThreadActive =
                  activeGroupRoute?.groupId === group.id && Boolean(activeGroupRoute.threadId)
                const expandedThreads = expandedGroupIds.has(group.id)
                const isDraggingGroup = groupDrag.draggingId === group.id
                const isRenamingGroup = renamingGroupId === group.id

                return (
                  <div
                    key={group.id}
                    data-reorder-id={group.id}
                    className={`kv-bot-group-sidebar-item kv-sidebar-group${isDraggingGroup ? ' is-dragging' : ''}`}
                  >
                    <div
                      onPointerDown={(e) => {
                        if (!isRenamingGroup) groupDrag.startDrag(e, group.id)
                      }}
                      onContextMenu={(e) => {
                        e.preventDefault()
                        e.stopPropagation()
                        setGroupMenuState({
                          groupId: group.id,
                          anchor: { left: e.clientX, top: e.clientY },
                        })
                      }}
                      className={`kv-sidebar-group-row kv-bot-sidebar-row group flex min-w-0 items-center rounded-lg ${
                        isMainGroupActive ? 'is-active' : isGroupThreadActive ? 'is-topic-active' : ''
                      }${groupMenuState?.groupId === group.id ? ' is-menu-open' : ''}`}
                    >
                      {isRenamingGroup ? (
                        <div className="flex h-full min-w-0 flex-1 items-center gap-[9px] pl-[11px] pr-2" data-no-drag>
                          <BotGroupAvatar members={groupMemberBots} size={22} />
                          <input
                            ref={groupRenameInputRef}
                            type="text"
                            maxLength={80}
                            value={groupRenameDraft}
                            onChange={(e) => setGroupRenameDraft(e.target.value)}
                            onBlur={() => void commitRenameGroup(group)}
                            onKeyDown={(e) => {
                              if (e.key === 'Enter') {
                                e.preventDefault()
                                void commitRenameGroup(group)
                              } else if (e.key === 'Escape') {
                                e.preventDefault()
                                setRenamingGroupId(null)
                              }
                            }}
                            className="h-6 min-w-0 flex-1 rounded border border-[var(--accent)] bg-transparent px-1.5 text-[13px] font-medium leading-none text-[var(--text)] outline-none"
                          />
                        </div>
                      ) : (
                        <>
                          <button
                            type="button"
                            onClick={() => setHash(botGroupHash(group.id, null))}
                            onDoubleClick={() => {
                              setRenamingGroupId(group.id)
                              setGroupRenameDraft(group.name)
                            }}
                            title={[
                              `${group.name} (${group.members.length})`,
                              groupMemberBots.map((b) => `@${b.name}`).join(' · '),
                            ]
                              .filter(Boolean)
                              .join('\n')}
                            className="flex h-full min-w-0 flex-1 items-center gap-[9px] pl-[11px] pr-1 text-left text-[13px] font-medium"
                          >
                            <span className="relative inline-flex shrink-0">
                              <BotGroupAvatar members={groupMemberBots} size={22} />
                              {isGroupWaiting ? (
                                <span
                                  className="kv-bot-wait-dot"
                                  title={zh ? '群内成员等待确认或回答' : 'Member waiting for input'}
                                />
                              ) : isGroupRunning ? (
                                <span className="kv-bot-run-dot" aria-hidden="true" />
                              ) : null}
                            </span>
                            <span className="min-w-0 flex-1 truncate">{group.name}</span>
                          </button>

                          <div className="kv-bot-row-trailing">
                            <span className="kv-bot-row-meta pointer-events-none">
                              <span className="kv-bot-count-pill">
                                {zh ? `${group.members.length}人` : group.members.length}
                              </span>
                            </span>
                            <div className="kv-bot-row-actions">
                              <IconButton
                                size="xs"
                                data-no-drag
                                onClick={(e) => {
                                  e.stopPropagation()
                                  const rect = e.currentTarget.getBoundingClientRect()
                                  setGroupMenuState({
                                    groupId: group.id,
                                    anchor: { left: Math.max(8, rect.right - 180), top: rect.bottom + 4 },
                                  })
                                }}
                                label={zh ? '群聊菜单' : 'Group actions'}
                              >
                                <MoreHorizontal size={14} />
                              </IconButton>
                              <IconButton
                                size="xs"
                                data-no-drag
                                onClick={(e) => {
                                  e.stopPropagation()
                                  void createGroupThreadFromSidebar(group)
                                }}
                                label={zh ? '新建群子话题' : 'New group thread'}
                              >
                                <SquarePen size={13} strokeWidth={1.75} />
                              </IconButton>
                            </div>
                          </div>

                          {group.threads.length > 0 && (
                            <button
                              type="button"
                              data-no-drag
                              onClick={(e) => {
                                e.stopPropagation()
                                setExpandedGroupIds((prev) => {
                                  const next = new Set(prev)
                                  if (next.has(group.id)) next.delete(group.id)
                                  else next.add(group.id)
                                  return next
                                })
                              }}
                              aria-label={
                                expandedThreads
                                  ? (zh ? '收起群子话题' : 'Collapse group threads')
                                  : (zh ? '展开群子话题' : 'Expand group threads')
                              }
                              aria-expanded={expandedThreads}
                              className="mr-0.5 flex h-5 w-5 shrink-0 items-center justify-center rounded text-[var(--text-muted)] transition-colors hover:text-[var(--text)]"
                            >
                              <ChevronRight
                                size={12}
                                strokeWidth={2}
                                className={`transition-transform duration-[var(--kv-dur-fast)] ${
                                  expandedThreads ? 'rotate-90' : ''
                                }`}
                              />
                            </button>
                          )}
                        </>
                      )}
                    </div>

                    {group.threads.length > 0 && (
                      <div className={`kv-bot-collapse ${expandedThreads ? 'is-open' : ''}`}>
                        <div className="kv-bot-collapse-clip">
                          <div className="kv-bot-collapse-body ml-[21px] mt-0.5 space-y-0.5 border-l border-[color-mix(in_srgb,var(--text)_10%,transparent)] pl-1.5">
                            {group.threads.map((t) => {
                              const activeThread =
                                activeGroupRoute?.groupId === group.id
                                && activeGroupRoute.threadId === t.id
                              const threadRunning = t.members.some((m) =>
                                generatingConversationIds.has(m.conversationId),
                              )
                              const threadLabel =
                                t.title?.trim() || (zh ? '新话题' : 'Untitled Thread')
                              return (
                                <button
                                  key={t.id}
                                  type="button"
                                  onClick={() => setHash(botGroupHash(group.id, t.id))}
                                  className={`kv-sidebar-group-row flex h-7 w-full items-center gap-2 rounded-md px-2 text-left text-[12.5px] ${
                                    activeThread
                                      ? 'is-active font-medium text-[var(--text)]'
                                      : 'text-[var(--text-muted)] hover:text-[var(--text)]'
                                  }`}
                                >
                                  <span className="min-w-0 flex-1 truncate">{threadLabel}</span>
                                  {threadRunning && (
                                    <span className="h-1.5 w-1.5 shrink-0 rounded-full bg-[var(--accent)]" />
                                  )}
                                </button>
                              )
                            })}
                          </div>
                        </div>
                      </div>
                    )}
                  </div>
                )
              })}

              {rows.length === 0 && groupRooms.length === 0 ? (
                <button
                  type="button"
                  onClick={() => setNewBotOpen(true)}
                  className="kv-bot-empty-card kv-bot-ghost-hover group flex w-full items-center gap-2.5 rounded-lg px-2 py-1.5 text-left"
                >
                  <span className="flex shrink-0 items-center -space-x-1 py-0.5">
                    <span className="kv-bot-trio-item kv-bot-trio-left">
                      <BotAvatar avatar={{ kind: 'mascot', id: 'sunbird' }} color="#e07b18" size={19} />
                    </span>
                    <span className="kv-bot-trio-item kv-bot-trio-mid z-10 drop-shadow-[0_1px_1.5px_rgba(15,23,42,0.16)]">
                      <BotAvatar avatar={{ kind: 'mascot', id: 'seahorse' }} color="#1d6bf0" size={22} />
                    </span>
                    <span className="kv-bot-trio-item kv-bot-trio-right">
                      <BotAvatar avatar={{ kind: 'mascot', id: 'otter' }} color="#1d8f65" size={19} />
                    </span>
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-[12.5px] font-medium text-[var(--text)]">
                      {zh ? '创建第一位数字员工' : 'Create your first Bot'}
                    </span>
                    <span className="block truncate text-[10.5px] text-[var(--text-muted)]">
                      {zh ? '独立记忆 · 事项跟进闭环' : 'Persistent memory & items'}
                    </span>
                  </span>
                </button>
              ) : (
              rows.map((row) => {
                const { bot, editable, linkedTopics } = row
                const id = row.key
                const topics = editable ? topicsByBot.get(bot.id) ?? [] : []
                const topicCount = topics.length + linkedTopics.length
                const expandedTopics = expandedBotIds.has(id)
                const showAllTopics = showAllTopicBotIds.has(id)
                const previewTopics = showAllTopics ? topics : topics.slice(0, TOPIC_PREVIEW_LIMIT)
                const homeId = (editable || row.environmentId === hostId) ? bot.homeConversationId ?? undefined : undefined
                const isHomeActive = Boolean(homeId) && currentConversationId === homeId
                const isTopicActive = editable
                  ? topics.some((c) => c.id === currentConversationId)
                  : row.environmentId === hostId && linkedTopics.some((t) => t.id === currentConversationId)
                const isBotGenerating = isRunning(row)
                const showNeedsYou = !bot.paused && bot.needsYouCount > 0
                const homeWait =
                  (homeId ? waitingConversations?.get(homeId) : undefined)
                  ?? (!expandedTopics
                    ? topics.map((t) => waitingConversations?.get(t.id)).find(Boolean)
                    : undefined)
                const homeRunMark = homeId ? conversationRunMarks?.get(homeId) : undefined
                const homeConv = homeId ? conversations.find((c) => c.id === homeId) : undefined
                const collapsedUnreadTopic =
                  !expandedTopics
                  && topics.some(
                    (c) => conversationRunMarks?.get(c.id) === 'unread' || Boolean(c.triage?.unread),
                  )
                const hasUnreadDot =
                  !isHomeActive
                  && !isTopicActive
                  && (homeRunMark === 'unread'
                    || Boolean(homeConv?.triage?.unread)
                    || row.homeUnread
                    || (!expandedTopics && linkedTopics.some(topic => topic.thread.unread))
                    || collapsedUnreadTopic
                    || bot.unseenItemActivity)
                const homeScheduleNames = homeId ? scheduledTaskNamesByConversation?.get(homeId) : undefined
                const isDragging = editable && botDrag.draggingId === bot.id
                const isRenaming = row.ready && renamingKey === row.key

                return (
                  <div
                    key={row.key}
                    data-reorder-id={editable?.id}
                    className={`${editable ? 'kv-bot-sidebar-group ' : ''}kv-sidebar-group${isDragging ? ' is-dragging' : ''}`}
                  >
                    <div
                      onPointerDown={(e) => {
                        if (editable && !isRenaming) botDrag.startDrag(e, bot.id)
                      }}
                      onContextMenu={(e) => {
                        if (!row.ready) return
                        e.preventDefault()
                        e.stopPropagation()
                        setMenuState({
                          key: row.key,
                          anchor: { left: e.clientX, top: e.clientY },
                        })
                      }}
                      className={`kv-sidebar-group-row kv-bot-sidebar-row group flex min-w-0 items-center rounded-lg ${
                        isHomeActive ? 'is-active' : isTopicActive ? 'is-topic-active' : ''
                      }${menuState?.key === row.key ? ' is-menu-open' : ''}`}
                    >
                      {isRenaming ? (
                        <div className="flex h-full min-w-0 flex-1 items-center gap-[9px] pl-[11px] pr-2" data-no-drag>
                          <span className="inline-flex shrink-0">
                            <BotAvatar avatar={bot.avatar} color={bot.color} size={22} paused={bot.paused} />
                          </span>
                          <input
                            ref={renameInputRef}
                            type="text"
                            maxLength={64}
                            value={renameDraft}
                            onChange={(e) => setRenameDraft(e.target.value)}
                            onBlur={() => void commitRenameBot(row)}
                            onKeyDown={(e) => {
                              if (e.key === 'Enter') {
                                e.preventDefault()
                                void commitRenameBot(row)
                              } else if (e.key === 'Escape') {
                                e.preventDefault()
                                setRenamingKey(null)
                              }
                            }}
                            className="h-6 min-w-0 flex-1 rounded border border-[var(--accent)] bg-transparent px-1.5 text-[13px] font-medium leading-none text-[var(--text)] outline-none"
                          />
                        </div>
                      ) : (
                        <>
                          <button
                            type="button"
                            disabled={!row.ready}
                            onClick={() => openRow(row)}
                            onDoubleClick={() => startRenameBot(row)}
                            title={[
                              bot.soulSummary ? `${bot.name} — ${bot.soulSummary}` : bot.name,
                              isBotGenerating ? (zh ? '数字员工正在处理' : 'Bot is working') : undefined,
                              row.owner?.label,
                            ].filter(Boolean).join('\n')}
                            aria-description={row.owner?.label}
                            className={`flex h-full min-w-0 flex-1 items-center gap-[9px] pl-[11px] pr-1 text-left text-[13px] ${
                              isHomeActive ? 'font-medium text-[var(--text)]' : 'font-medium'
                            }`}
                          >
                            <span className="relative inline-flex shrink-0">
                              <BotAvatar
                                avatar={bot.avatar}
                                color={bot.color}
                                size={22}
                                paused={bot.paused}
                              />
                              {homeWait ? (
                                <span
                                  className="kv-bot-wait-dot"
                                  title={zh ? '等待你的权限确认或回答' : 'Waiting for approval'}
                                />
                              ) : isBotGenerating ? (
                                <span
                                  className="kv-bot-run-dot"
                                  aria-hidden="true"
                                />
                              ) : null}
                            </span>
                            <span className="min-w-0 flex-1 truncate">{bot.name}</span>
                          </button>
                          {isBotGenerating && (
                            <span className="sr-only" role="status">
                              {zh ? `${bot.name} 正在处理` : `${bot.name} is working`}
                            </span>
                          )}

                          <div className="kv-bot-row-trailing">
                            <span className="kv-bot-row-meta pointer-events-none">
                              {bot.paused ? (
                                <span className="kv-bot-count-pill">
                                  {zh ? '暂停' : 'Paused'}
                                </span>
                              ) : showNeedsYou ? null : bot.workingCount > 0 ? (
                                <span
                                  title={zh ? `${bot.workingCount} 项推进中` : `${bot.workingCount} working`}
                                  className="kv-bot-pop kv-bot-count-pill"
                                >
                                  {bot.workingCount}
                                </span>
                              ) : homeRunMark === 'failed' ? (
                                <span
                                  title={zh ? '主对话上一轮执行异常' : 'Last run failed'}
                                  className="h-1.5 w-1.5 shrink-0 rounded-full bg-red-500"
                                />
                              ) : hasUnreadDot ? (
                                <span
                                  className="h-1.5 w-1.5 shrink-0 rounded-full bg-blue-500"
                                  aria-label={zh ? '有新进展或回复' : 'Unread activity'}
                                />
                              ) : homeScheduleNames && homeScheduleNames.length > 0 ? (
                                <span
                                  title={homeScheduleNames.join(' · ')}
                                  className="inline-flex shrink-0 items-center justify-center text-[var(--text-muted)]"
                                >
                                  <Clock size={12} strokeWidth={1.85} />
                                </span>
                              ) : null}
                            </span>

                            {row.ready && <div className="kv-bot-row-actions">
                              <IconButton
                                size="xs"
                                data-no-drag
                                onClick={(e) => {
                                  e.stopPropagation()
                                  const rect = e.currentTarget.getBoundingClientRect()
                                  setMenuState({
                                    key: row.key,
                                    anchor: { left: Math.max(8, rect.right - 180), top: rect.bottom + 4 },
                                  })
                                }}
                                label={zh ? 'Bot 菜单' : 'Bot actions'}
                              >
                                <MoreHorizontal size={14} />
                              </IconButton>

                              <IconButton
                                size="xs"
                                data-no-drag
                                onClick={(e) => {
                                  e.stopPropagation()
                                  void createBotTopic(row)
                                }}
                                label={zh ? '新建子话题' : 'New topic'}
                              >
                                <SquarePen size={13} strokeWidth={1.75} />
                              </IconButton>
                            </div>}
                          </div>
                          {/* 待拍板和展开按钮都可点击，保留在可变宽操作区右侧。 */}
                          {showNeedsYou && (
                            <button
                              type="button"
                              data-no-drag
                              onClick={(e) => {
                                e.stopPropagation()
                                void openRow(row, 'bot_items')
                              }}
                              disabled={!row.ready}
                              title={zh ? '有事项等待你拍板' : 'Items need your input'}
                              className="kv-bot-pop mr-1 inline-flex h-[18px] min-w-[18px] shrink-0 items-center justify-center rounded-full bg-amber-500/16 px-[5.5px] text-[10.5px] font-semibold leading-none tabular-nums text-amber-700 transition-colors hover:bg-amber-500/25 dark:text-amber-300"
                            >
                              {bot.needsYouCount}
                            </button>
                          )}
                          {topicCount > 0 && (
                            <button
                              type="button"
                              data-no-drag
                              onClick={(e) => {
                                e.stopPropagation()
                                setExpandedBotIds((prev) => {
                                  const next = new Set(prev)
                                  if (next.has(id)) next.delete(id)
                                  else next.add(id)
                                  return next
                                })
                              }}
                              aria-label={expandedTopics ? (zh ? '收起子话题' : 'Collapse topics') : (zh ? '展开子话题' : 'Expand topics')}
                              aria-expanded={expandedTopics}
                              className="mr-0.5 flex h-5 w-5 shrink-0 items-center justify-center rounded text-[var(--text-muted)] transition-colors hover:text-[var(--text)]"
                            >
                              <ChevronRight
                                size={12}
                                strokeWidth={2}
                                className={`transition-transform duration-[var(--kv-dur-fast)] ${expandedTopics ? 'rotate-90' : ''}`}
                              />
                            </button>
                          )}
                        </>
                      )}
                    </div>

                    {topicCount > 0 && (
                      <div className={`kv-bot-collapse ${expandedTopics ? 'is-open' : ''}`}>
                        <div className="kv-bot-collapse-clip">
                          <div className="kv-bot-collapse-body ml-[21px] mt-0.5 border-l border-[color-mix(in_srgb,var(--text)_10%,transparent)] pl-1.5">
                            {editable ? <ConversationList
                              conversations={previewTopics}
                              reorder={topicReorderFor(bot.id)}
                              currentConversationId={currentConversationId}
                              generatingConversationIds={generatingConversationIds}
                              waitingConversations={waitingConversations}
                              titleGeneratingConversationIds={titleGeneratingConversationIds}
                              conversationRunMarks={conversationRunMarks}
                              scheduledTaskNamesByConversation={scheduledTaskNamesByConversation}
                              projects={EMPTY_PROJECTS}
                              sets={EMPTY_SETS}
                              lang={lang}
                              compact
                              groupForks={false}
                              showAssistantName={false}
                              onSelectConversation={(id, conversation) => {
                                onSelectConversation(id, conversation, { project: null, set: null })
                              }}
                              onOpenInPopout={onOpenInPopout}
                              onRenameConversation={onRenameConversation}
                              onRegenerateConversationTitle={(id) => onRegenerateConversationTitle(id)}
                              onTogglePinConversation={onTogglePinConversation}
                              onArchiveConversation={onArchiveConversation}
                              onExportConversation={onExportConversation}
                              onDeleteConversation={onDeleteConversation}
                              onMoveConversationToProject={NOOP_ASYNC}
                              onMoveConversationToSet={NOOP_ASYNC}
                            /> : onNavigateDevice && (showAllTopics ? linkedTopics : linkedTopics.slice(0, TOPIC_PREVIEW_LIMIT)).map(topic => (
                              <DeviceThreadLink
                                key={topic.key}
                                row={topic}
                                nested
                                lang={lang}
                                navigate={onNavigateDevice}
                                active={Boolean(currentConversationId && row.environmentId === hostId && topic.id === currentConversationId)}
                              />
                            ))}
                            {topicCount > TOPIC_PREVIEW_LIMIT && (
                              <button
                                type="button"
                                onClick={() => {
                                  setShowAllTopicBotIds((prev) => {
                                    const next = new Set(prev)
                                    if (next.has(id)) next.delete(id)
                                    else next.add(id)
                                    return next
                                  })
                                }}
                                className="kv-bot-ghost-hover ml-2 mt-0.5 rounded-md px-1.5 py-0.5 text-left text-[11.5px] font-medium text-[var(--text-muted)] hover:text-[var(--text)]"
                              >
                                {showAllTopics
                                  ? zh
                                    ? '收起'
                                    : 'Show less'
                                  : zh
                                    ? `展开全部 · ${topicCount}`
                                    : `Show all · ${topicCount}`}
                              </button>
                            )}
                          </div>
                        </div>
                      </div>
                    )}
                  </div>
                )
              })
            )}
            </div>
        )}
        <div className="kv-bot-sidebar-divider mx-2" />
      </section>

      <NewBotModal
        open={newBotOpen}
        lang={lang}
        directory={onNavigateDevice ? directory : undefined}
        rows={rows}
        onClose={() => setNewBotOpen(false)}
        onCreated={handleBotCreated}
      />

      <BotGroupModal
        open={groupModal.open}
        room={groupModal.room}
        lang={lang}
        onClose={() => setGroupModal({ open: false, room: null })}
        onSaved={(saved, isNew) => {
          setGroupModal({ open: false, room: null })
          if (sectionCollapsed) {
            setSectionCollapsed(false)
            rememberBotsCollapsed(false)
          }
          if (isNew) {
            setHash(botGroupHash(saved.id, null))
          }
        }}
        onDeleted={(deletedId) => {
          if (activeGroupRoute?.groupId === deletedId) {
            onConversationDeleted?.(currentConversationId ?? '')
          }
        }}
      />

      {newMenuAnchor && (
        <BotNewMenu
          anchor={newMenuAnchor}
          triggerEl={newMenuBtnRef.current}
          lang={lang}
          onNewBot={() => setNewBotOpen(true)}
          onNewGroup={() => setGroupModal({ open: true, room: null })}
          onClose={() => setNewMenuAnchor(null)}
        />
      )}

      {groupMenuState && menuGroup && (
        <BotGroupContextMenu
          anchor={groupMenuState.anchor}
          lang={lang}
          onOpenRoom={() => setHash(botGroupHash(menuGroup.id, null))}
          onNewThread={() => void createGroupThreadFromSidebar(menuGroup)}
          onManage={() => setGroupModal({ open: true, room: menuGroup })}
          onRename={() => {
            setRenamingGroupId(menuGroup.id)
            setGroupRenameDraft(menuGroup.name)
          }}
          onDelete={() => void deleteGroupFromSidebar(menuGroup)}
          onClose={() => setGroupMenuState(null)}
        />
      )}

      {menuState && menuRow && (
        <BotContextMenu
          bot={menuRow.bot}
          anchor={menuState.anchor}
          lang={lang}
          onCollaborate={onCollaborate && menuRow.environmentId && !menuRow.bot.paused && menuRow.bot.homeConversationId
            ? () => onCollaborate({ environmentId: menuRow.environmentId, id: menuRow.bot.id, homeConversationId: menuRow.bot.homeConversationId! })
            : undefined}
          onOpenHome={() => void openRow(menuRow)}
          onRename={() => startRenameBot(menuRow)}
          onNewTopic={() => void createBotTopic(menuRow)}
          onOpenDockTab={(tab) => void openRow(menuRow, tab)}
          onTogglePause={() => void updateBot(menuRow, { paused: !menuRow.bot.paused })}
          onOpenFolder={menuRow.editable && (!directory || menuRow.environmentId === directory.runtime.primaryLocalEnvironmentId)
            ? () => void api.openLocalFile(menuRow.editable!.homePath).catch((err) => notifyError(botErrorMessage(err)))
            : undefined}
          onDelete={() => void deleteBot(menuRow)}
          onClose={() => setMenuState(null)}
        />
      )}
    </>
  )
})
