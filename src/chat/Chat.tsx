import { getCurrentWindow } from '@tauri-apps/api/window'
import { createPortal } from 'react-dom'
import { memo, Profiler, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { flushSync } from 'react-dom'
import type { ConversationSelectionScope, ExtensionsNavItem } from './Sidebar'
import { getSharedEnvironmentRegistry, openEnvironmentRoute } from '../environment-runtime/public/index'
import type { BotEndpoint } from './bots/crossDeviceDelivery'
import type { DeviceWorkbenchTarget } from './devices/DeviceWorkbench'
import { DeviceInboxContext, useDeviceInbox } from './devices/deviceNotifications'
import { SidebarDeviceProvider } from './devices/SidebarDevices'
import { ChatSidebarBinding, type WindowPanels } from './ChatSidebarBinding'
import { ChatCenterViewport } from './ChatCenterViewport'
import { ChatGlobalOverlays } from './ChatGlobalOverlays'
import { marketUsePrompt } from './market/marketModel'
import type { MarketPlugin } from '../api/market'
import { getChatSettingsRoute, getLegacyPluginCenterRedirect } from './chatSettingsRoute'
import { useChatRouting } from './hooks/useChatRouting'
import { useSettingsExit } from './hooks/useSettingsExit'
import { useSidebarLayout } from './hooks/useSidebarLayout'
import { useMobileSidebarDrawer } from './hooks/useMobileSidebarDrawer'
import { useConversationRunMarks } from './hooks/useConversationRunMarks'
import { useAssistantActions } from './hooks/useAssistantActions'
import { createChatNavigationController } from './chatNavigationController'
import { createConversationWindowStore } from './conversationWarmCache'
import { EMPTY_HISTORY_DIRECTORY, isPartialConversation, mergeConversationMetadata } from './conversationHistoryWindow'
import { keepNewerTodoState, patchTodoState } from './subagents/agentTodoState'
import { keepNewerContextMeasurement } from './contextPanel'
import { keepNewerConversationTitle, patchConversationTitle } from './conversationTitle'
import { forgetChatReadingPosition, readingWindowAnchor } from './chatReadingPosition'
import { useTurnModelUpdates } from './hooks/useTurnModelUpdates'
import { createChatExecutionOwner } from './chatExecutionOwner'
import { createChatStreamLifecycleOwner, type StreamLifecycleResult } from './chatStreamLifecycleOwner'
import { createChatPopoutOwnershipOwner } from './chatPopoutOwnershipOwner'
import { createRunInteractionInbox } from './runInteractionInbox'
import { createChatSendController, type SendPresentationEvent } from './chatSendController'
import { BotDirectHistoryProvider, BotDirectHistoryTitlebar } from './bots/BotDirectHistory'
import { createChatRunCommands, type RunCommandPresentationEvent } from './chatRunCommands'
import { createStreamPreviewOwner } from './streamPreviewOwner'
import { useExternalSendQueue } from './hooks/useExternalSendQueue'
import { useMessageQueue, useRunningSubmitMode } from './hooks/useMessageQueue'
import type { QueuedMessage } from './hooks/useMessageQueue'
import { useComposerDraft } from './hooks/useComposerDraft'
import { useProjectDevelopment, withHostProjectModel, type ProjectModels } from './projectDevelopment'
import { useTauriEvent } from './hooks/useTauriEvent'
import {
  getRouteConversationId,
  getScheduleRoute,
  hashPath,
  isChatKnowledgeCenterPath,
  isChatMcpCenterPath,
  isChatNotesPath,
  isChatPluginCenterPath,
  isChatMediaPath,
  isChatOnboardingRoute,
  isChatSkillCenterPath,
  isChatAutomationsPath,
  isChatSchedulesPath,
  conversationHash,
  scheduleHash,
  extensionsNavItemForView,
  getRouteGroup,
  setHash,
} from './chatRoutes'
import { AsyncQuestionsContext, useAsyncQuestionsValue } from './asyncQuestionsContext'
import { ChatTitlebar } from './ChatTitlebar'
import { usePanelShiftMotion } from './usePanelShiftMotion'
import { deriveToolStatusHint, findUnavailableRecommendedTools } from './toolAvailability'
import { useChatToolIndicator } from './hooks/useChatToolIndicator'
import { useConversationContext, useRefreshContextOnSettingsChange } from './hooks/useConversationContext'
import { useConversationMetaMutations } from './hooks/useConversationMetaMutations'
import { useMessageActions } from './hooks/useMessageActions'
import { ConversationTitlebarControls, type PendingConversationHeaderHint } from './ConversationTitlebarControls'
import { openPeerThreadViewer, parsePeerDelegatedThreadId } from './devices/peerThreadViewerStore'
import {
  captureConversationNavigation,
  completeConversationTransition,
  getConversationTransitionSnapshot,
  useAwaitingInitialTarget,
  invalidateConversationTransition,
  isCurrentConversationNavigation,
} from './conversationTransitionStore'
import type { AssistantStreamStats, MessageListProps } from './MessageList'
import type { InputBarProps } from './InputBar'
import { useExternalAgents } from './externalRuntimeCatalog'
import { deriveDshPresetModes, derivePermissionModes, useDshCustomPresets } from './composer/permissionModes'
import { ContextIndicator } from './ContextIndicator'
import {
  agentRuntimesEqual,
  BUILTIN_AGENT_RUNTIME,
  chatApi as standaloneApi,
  chatApiFor,
  normalizeAgentRuntime,
  type SidebarConversations,
} from './api'
import { desktopComposerDefaults, hostRuntime, loadLastAgentRuntime, sameComposerDefaults, usesDesktopChoices } from './lastAgentRuntime'
import { isRemoteWebSession } from '../api/remoteBridge'
import { flushAutomationDraft } from './automation/automationDraftStore'
import { flushNoteDraft } from './notes/notesDraftStore'
import { loadLastModel, resolvePreferredChatModel } from '../data/chatModelPreference'
import {
  asThinkingLevel,
  loadLastThinkingLevel,
  loadLastWebSearchMode,
  persistLastChatModelToSettings,
} from './composer/composerPreferences'
import {
  resolveSendSkillId,
  normalizeSkill,
  skillRecommendedTools,
  skillsForExpert,
} from './centers/skillSelection'
import {
  conversationLastMessageContent,
  optimisticConversationListItem,
  patchOptimisticConversationTitle,
  pruneSettledOptimisticItems,
  settleOptimisticConversationListItems,
} from './optimisticSidebar'
import { additionalDirectoriesOf, isPlainBlankConversation } from './conversationFields'
import { isEmptyChatPresentation } from './emptyHero'
import {
  chatTitlebarMacInsetClass,
  chatTitlebarRowClass,
  isMac,
  usesNativeTitlebar,
} from './platform'
import type {
  ChatMessage,
  ChatProject,
  ChatSet,
  Conversation,
  ConversationListItem,
  ConversationSearchHit,
  AgentPlanMode,
  AgentPlanState,
  AgentTodoState,
  GoalState,
  PendingAttachment,
  SkillMeta,
  ModelRef,
  WebSearchMode,
} from './types'
import {
  api,
  builtinWebSearchSupported,
  resolveProviderWebSearchMode,
  type ChatHookPayload,
} from '../api/tauri'
import { getSettingsCached, subscribeSettings, updateSettingsCached } from '../api/settingsCache'
import { environmentReadScope, environmentView, requireCurrentView, subscribeEnvironmentView, subscribeReadScope } from '../api/environmentView'
import { knownChatConversationRevision, recordChatConversationRevision, setExclusiveConversationIds } from '../api/chatProtocol'
import { notifyError, publishNotice } from '../components/appNoticeStore'
import type { SettingsShellHandle } from '../settings/public/shell'
import { useChatUpdateExperience } from './hooks/useChatUpdateExperience'
import { confirmDialog } from '../components/dialogQueue'
import { i18n, LangContext, type Lang } from '../components/i18n'
import { estimateTokens } from '../utils/tokens'
import {
  forgetRememberedChatRoute,
} from './persistence'
import { RightDock } from './dock/RightDock'
import { useProjectRepositories } from './dock/useProjectRepositories'
import { useRightDock } from './hooks/useRightDock'
import { hasActiveComposerForDraft, insertTextIntoComposer, mergeTextIntoComposerDraft } from './composerInsert'
import { draftKey, updateComposerDraft, type BotDirectReplyQuote } from './composerDraft'
import { ChatDockTabContext, requestDockMarkdownPreview, requestDockSideAsk } from './dock/dockPreview'
import { clearSideAskSession, migrateSideAskSession, sideAskSessionKeyFor } from './dock/sideAskStore'
import { isTauriRuntime } from './utils'
import { onChatImageViewerOpen, type ChatImageViewerItem } from './imageViewer'
import {
  getCoarse as getStreamCoarse,
  reset as resetStreamSnapshot,
  setCoarse as setStreamCoarse,
  useStreamCoarse,
} from './streamingStore'
import {
  resetGroups,
} from './groupStreamingStore'
import { createDeviceNavigationProbe, onChatPerfProfiler, useChatPerfLongTaskProbe, useChatPerfRenderProbe } from './chatPerformanceProbe'
import { ChatRouteKeepAlive } from './ChatRouteKeepAlive'
import { ChatConversationPane } from './ChatConversationPane'
import { GoalCard } from './subagents/GoalCard'
import { composerGoal, useGoalDraft } from './subagents/goalPresentation'
import { PopoutOccupiedPlaceholder } from './popout/PopoutOccupiedPlaceholder'
import { emptyPopoutConversation, stripConversationMessages } from './popout/conversationStub'
import {
  findSubagentToolIndex,
  isStreamTerminal,
  mergeSubagentProgress,
  messageToolCalls,
} from './streamApply'
import { isPlanApproval } from './toolApproval'
import { PendingInteractionSlot } from './PendingInteractionSlot'
import { botDirectMessageRef, isBotSyntheticUserMessage } from '../api/botContracts'

type ChatView = import('./routeCodec').ChatView

interface ChatProps {
  lang?: Lang
  onSettingsChange: () => void
  /**
   * 首屏内容就绪回调（一次性）。宿主（App）据此把窗口 show 从“App 挂载即弹出”推迟到
   * “Chat 首屏可渲染”，避免窗口弹出后仍在转圈。初始视图为设置页时，就绪信号来自
   * SettingsShell 的 onReady；其余视图挂载后即视为骨架就绪。
   */
  onContentReady?: () => void
}

// 设置当前视图的流式错误（写 streamingStore 的 coarse 片）。模块级函数，调用点无需进
// useCallback 依赖。注意：与 setStreamErrorForConversation 不同，这里只改当前视图、不写
// streamErrorsRef（保持原 setStreamError(useState) 的语义）。
function setStreamError(error: string): void {
  setStreamCoarse({ streamError: error })
}

type SendMessageOptions = {
  planMessageId?: string
  botDirectReplyTo?: string
  forceNewConversation?: boolean
  conversationOverride?: Conversation | null
  /** 外部队列可记录已创建/已 patch 的会话，失败重试继续该会话。 */
  onPartialConversation?: (conversation: Conversation) => void
  /** 前置校验完成、消息正式进入本地发送流程；输入框可立即清空。 */
  onAccepted?: () => void
  /** 显式指定本次发送的 Skill（插件市场“使用”）；不传则沿用当前会话的 Skill。 */
  skillId?: string | null
}

/** 稳定空数组：没有排队消息或消息列表为空时不要每次渲染都造一个新引用。 */
const NO_QUEUED_MESSAGES: QueuedMessage[] = []
const EMPTY_MESSAGES: ChatMessage[] = []

// 仅存每个存活已验证会话上已确认过的轻量会话外观摘要（最多 64 条），供切对话/切设备返回
// 加载期间直接展示顶栏模型栏或 Bot 标识，不替代后端权威数据、绝不参与写回。
const sessionConversationHeaderHints = new Map<string, PendingConversationHeaderHint>()
const MAX_SESSION_HEADER_HINTS = 64

// 按设备连接 + 作用域（Bot / 项目 / 全局目录）缓存技能列表，避免同设备跨对话或切机返回重复拉取。
const sessionSkillsCache = new Map<string, { session: number; skills: SkillMeta[]; fetchedAt: number }>()
const SKILLS_CACHE_TTL_MS = 120_000
const MAX_SESSION_SKILLS_CACHE = 32

function rememberSkillsCache(
  store: Map<string, { session: number; skills: SkillMeta[]; fetchedAt: number }>,
  key: string,
  session: number,
  skills: SkillMeta[],
) {
  store.delete(key)
  store.set(key, { session, skills, fetchedAt: Date.now() })
  if (store.size > MAX_SESSION_SKILLS_CACHE) {
    store.delete(store.keys().next().value!)
  }
}

function invalidateSkillsCache(
  session: number,
  localStore: Map<string, { session: number; skills: SkillMeta[]; fetchedAt: number }>,
) {
  localStore.clear()
  if (session <= 0) return
  for (const [key, entry] of sessionSkillsCache) {
    if (entry.session === session) sessionSkillsCache.delete(key)
  }
}

function headerHintCacheKey(scope: number, environmentId: string, conversationId: string): string {
  return JSON.stringify([scope, environmentId, conversationId])
}

function rememberSessionHeaderHint(scope: number, environmentId: string, hint: PendingConversationHeaderHint): void {
  if (scope <= 0) return
  const key = headerHintCacheKey(scope, environmentId, hint.id)
  sessionConversationHeaderHints.delete(key)
  sessionConversationHeaderHints.set(key, hint)
  if (sessionConversationHeaderHints.size > MAX_SESSION_HEADER_HINTS) {
    sessionConversationHeaderHints.delete(sessionConversationHeaderHints.keys().next().value!)
  }
}

function headerHintFromConversation(conversation: Conversation): PendingConversationHeaderHint {
  return {
    id: conversation.id,
    title: conversation.title,
    botId: conversation.bot_id ?? conversation.botId ?? null,
    projectId: conversation.project_id ?? conversation.projectId ?? null,
    worktreePath: conversation.worktree?.path ?? null,
    agentRuntime: normalizeAgentRuntime(conversation),
    providerId: conversation.provider_id,
    model: conversation.model,
    thinkingLevel: conversation.thinking_level ?? conversation.thinkingLevel ?? null,
  }
}

function headerHintFromListItem(item: ConversationListItem): PendingConversationHeaderHint | null {
  const rawRuntime = item.agent_runtime ?? item.agentRuntime
  const botId = item.bot_id ?? item.botId ?? null
  const hasKnownRuntime = Boolean(rawRuntime || item.provider_id || item.model || botId)
  if (!hasKnownRuntime) return null
  return {
    id: item.id,
    title: item.title,
    botId,
    projectId: item.project_id ?? item.projectId ?? null,
    worktreePath: item.worktree?.path ?? null,
    agentRuntime: rawRuntime ? normalizeAgentRuntime(item) : null,
    providerId: item.provider_id,
    model: item.model,
    thinkingLevel: null,
  }
}

function sameSidebarConversationItem(
  previous: ConversationListItem | null,
  next: ConversationListItem | null,
): boolean {
  if (previous === next) return true
  if (!previous || !next) return false
  return previous.id === next.id
    && previous.title === next.title
    && previous.preview === next.preview
    && previous.provider_id === next.provider_id
    && previous.model === next.model
    && previous.message_count === next.message_count
    && previous.created_at === next.created_at
    && previous.pinned === next.pinned
    && previous.folder === next.folder
    && (previous.project_id ?? previous.projectId ?? null) === (next.project_id ?? next.projectId ?? null)
    && (previous.set_id ?? previous.setId ?? null) === (next.set_id ?? next.setId ?? null)
    && (previous.assistant_id ?? previous.assistantId ?? null) === (next.assistant_id ?? next.assistantId ?? null)
    && (previous.assistant_name ?? previous.assistantName ?? null) === (next.assistant_name ?? next.assistantName ?? null)
    && (previous.forked_from ?? previous.forkedFrom ?? null) === (next.forked_from ?? next.forkedFrom ?? null)
    && (previous.bot_id ?? previous.botId ?? null) === (next.bot_id ?? next.botId ?? null)
    && (previous.worktree?.branch ?? null) === (next.worktree?.branch ?? null)
    && (previous.worktree?.path ?? null) === (next.worktree?.path ?? null)
    && agentRuntimesEqual(normalizeAgentRuntime(previous), normalizeAgentRuntime(next))
}

// The window owns the sidebar and the title strip. Only the editor's stream,
// draft and command leases are retired when the entity belongs to another host.
export default function Chat(props: ChatProps) {
  useLayoutEffect(() => {
    return subscribeEnvironmentView(() => {
      invalidateConversationTransition()
      resetStreamSnapshot()
      setStreamCoarse({ streamError: '' })
      resetGroups()
    })
  }, [])
  const view = useSyncExternalStore(subscribeEnvironmentView, environmentView)
  // These belong to the native window. Switching the editor must not resize it
  // or reinstall viewport/long-task observers.
  const sidebarLayout = useSidebarLayout()
  const closeDrawer = sidebarLayout.closeMobileDrawer
  useLayoutEffect(() => { closeDrawer() }, [view, closeDrawer])
  useChatPerfLongTaskProbe()
  const { onContentReady } = props
  const contentReady = useRef(false)
  const emitReady = useCallback(() => {
    if (contentReady.current) return
    contentReady.current = true
    onContentReady?.()
  }, [onContentReady])
  const [windows] = useState(createConversationWindowStore)
  const [navigationProbe] = useState(createDeviceNavigationProbe)
  useEffect(() => () => windows.clear(), [windows])
  const inbox = useDeviceInbox(!!view.environmentId)
  const pendingPanel = useRef<DeviceWorkbenchTarget | null>(null)
  const [panels, setPanels] = useState<WindowPanels>({ sidebar: null, drawerOpen: false })
  const [panelRow, setPanelRow] = useState<HTMLDivElement | null>(null)
  const [titlebar, setTitlebar] = useState<HTMLDivElement | null>(null)
  return <DeviceInboxContext.Provider value={inbox}><SidebarDeviceProvider enabled={!!view.environmentId}>
    <div
      className={`chat-window-shell${usesNativeTitlebar ? ' chat-window-shell--native-titlebar' : ''}`}
      data-mobile-drawer-open={panels.drawerOpen ? '1' : undefined}
    >
      {!usesNativeTitlebar && <div className="contents" ref={setTitlebar} />}
      <div ref={setPanelRow} className="relative flex min-h-0 w-full flex-1">
        {panels.sidebar}
        <ChatEditor navigationProbe={navigationProbe} windows={windows} key={view.revision} {...props} pendingPanel={pendingPanel}
          titlebar={titlebar} panelRow={panelRow} setPanels={setPanels} sidebarLayout={sidebarLayout} onContentReady={emitReady} />
      </div>
    </div>
  </SidebarDeviceProvider></DeviceInboxContext.Provider>
}

const ChatEditor = memo(function ChatEditor({
  lang: uiLang = 'zh', onSettingsChange, onContentReady: emitContentReady, sidebarLayout, pendingPanel, panelRow, titlebar, setPanels, windows, navigationProbe,
}: ChatProps & {
  onContentReady: () => void
  sidebarLayout: ReturnType<typeof useSidebarLayout>
  windows: ReturnType<typeof createConversationWindowStore>
  navigationProbe: ReturnType<typeof createDeviceNavigationProbe>
  pendingPanel: { current: DeviceWorkbenchTarget | null }
  panelRow: HTMLDivElement | null
  titlebar: HTMLDivElement | null
  setPanels: (panels: WindowPanels) => void
}) {
  const [view] = useState(environmentView)
  const [chatApi] = useState(() => view.environmentId ? chatApiFor(view) : standaloneApi)
  useChatPerfRenderProbe('Chat', { view: hashPath() })
  const [dockToolbarHost, setDockToolbarHost] = useState<HTMLDivElement | null>(null)
  const [imageViewerToolbarHost, setImageViewerToolbarHost] = useState<HTMLDivElement | null>(null)
  const [automationToolbarHost, setAutomationToolbarHost] = useState<HTMLDivElement | null>(null)
  const [chatView, setChatView] = useState<ChatView>(() => {
    const path = hashPath()
    if (isChatOnboardingRoute(path)) return 'onboarding'
    const legacyPlugin = getLegacyPluginCenterRedirect(window.location.hash)
    if (legacyPlugin) return legacyPlugin.view
    if (getChatSettingsRoute(window.location.hash)) return 'settings'
    if (isChatPluginCenterPath(path)) return 'plugins'
    if (isChatSkillCenterPath(path)) return 'skill'
    if (isChatMcpCenterPath(path)) return 'mcp'
    if (isChatKnowledgeCenterPath(path)) return 'knowledge'
    if (isChatNotesPath(path)) return 'notes'
    if (isChatMediaPath(path)) return 'media'
    if (isChatAutomationsPath(path)) return 'automations'
    if (isChatSchedulesPath(path)) return 'schedules'
    return 'conversation'
  })
  const tasksLeaveGuardRef = useRef<(() => Promise<boolean>) | null>(null)
  const registerTasksLeaveGuard = useCallback((guard: (() => Promise<boolean>) | null) => {
    tasksLeaveGuardRef.current = guard
  }, [])
  const requestTasksLeave = useCallback(async () => {
    return await tasksLeaveGuardRef.current?.() ?? true
  }, [])
  // 首屏就绪只发一次。初始视图是设置页则等 SettingsShell.onReady；否则挂载后即发。
  const initialViewIsSettingsRef = useRef(chatView === 'settings')
  useLayoutEffect(() => {
    // 初始设置页把就绪信号委托给 SettingsShell.onReady（数据就绪才可渲染）；
    // 其余初始视图（会话/助手/技能/引导）挂载即有骨架，直接发信号。
    if (!initialViewIsSettingsRef.current) emitContentReady()
  }, [emitContentReady])
  const [currentConversation, setCurrentConversation] = useState<Conversation | null>(null)
  const [historyLoadError, setHistoryLoadError] = useState<{ conversationId: string; message: string } | null>(null)
  const readScope = useSyncExternalStore(subscribeReadScope, environmentReadScope)
  const localHeaderHintsRef = useRef<Map<string, PendingConversationHeaderHint>>(new Map())
  useEffect(() => {
    if (!currentConversation) return
    const hint = headerHintFromConversation(currentConversation)
    localHeaderHintsRef.current.set(hint.id, hint)
    rememberSessionHeaderHint(readScope, view.environmentId, hint)
  }, [currentConversation, readScope, view.environmentId])
  const warmConversationCache = useMemo(
    () => windows.forEditor(readScope, chatApi.getConversationWindow), [windows, readScope, chatApi],
  )
  const [resumingId, setResumingId] = useState<string | null>(null)
  const resumingIdRef = useRef<string | null>(null)
  const resuming = currentConversation !== null && currentConversation.id === resumingId
  const [conversationRenderRequestId, setConversationRenderRequestId] = useState(0)
  /** 全局搜索跳转目标；MessageList 完成滚动后清空。 */
  const [messageFocus, setMessageFocus] = useState<{ messageId: string; reasoning?: boolean } | null>(null)
  const {
    collapsed: sidebarCollapsed,
    width: sidebarWidth,
    setCollapsed: setSidebarCollapsedPersisted,
    collapse: handleCollapseSidebar,
    setWidth: handleSidebarWidthChange,
    isMobileViewport,
    closeMobileDrawer,
  } = sidebarLayout
  const [searchOpen, setSearchOpen] = useState(false)
  const createProjectRef = useRef<() => void>(null)
  const [selectedProject, setSelectedProject] = useState<ChatProject | null>(null)
  useLayoutEffect(() => {
    navigationProbe.commit(view.environmentId, currentConversation?.id, selectedProject?.id)
  }, [navigationProbe, view, currentConversation?.id, selectedProject?.id])
  const currentConversationIsBlank = isPlainBlankConversation(currentConversation)
  const draftProjectId = currentConversation
    ? currentConversationIsBlank ? currentConversation.project_id ?? currentConversation.projectId : null
    : selectedProject?.id
  const localProject = useProjectDevelopment(draftProjectId)
  const [hostProjects, setHostProjects] = useState<ProjectModels>()
  const hostProject = draftProjectId ? hostProjects?.[draftProjectId] : undefined
  const projectDevelopment = useMemo(() => draftProjectId
    ? withHostProjectModel(draftProjectId, localProject, hostProject)
    : null, [draftProjectId, localProject, hostProject])
  const [selectedSet, setSelectedSet] = useState<ChatSet | null>(null)
  // 流式高频状态已移到 streamingStore（useSyncExternalStore）。Chat 只订阅 coarse 这一片
  // （streaming/streamFrozen/cancelling/streamError，边沿才变），用于 showEmptyHero / drain 判定；
  // 内容快照由 MessageList 直接订阅，避免每帧 token 拖着整个 Chat 重渲。
  const streamCoarse = useStreamCoarse()
  const localChoices = usesDesktopChoices()
  const supportsPopouts = view.primaryLocal && !isRemoteWebSession()
  const [popoutOwner] = useState(() => createChatPopoutOwnershipOwner(chatApi))
  const popoutConversationIds = useSyncExternalStore(popoutOwner.subscribe, popoutOwner.membership)
  const conversationOccupied = Boolean(currentConversation?.id && popoutConversationIds.has(currentConversation.id))
  /** 会话执行身份与乐观用户消息跨导航存活；高频正文仍在专用展示 store。 */
  const [executionOwner] = useState(() => createChatExecutionOwner(undefined, chatApi))
  useTurnModelUpdates(executionOwner, setCurrentConversation)
  const [previewOwner] = useState(createStreamPreviewOwner)
  const [streamLifecycleOwner] = useState(() => createChatStreamLifecycleOwner(
    executionOwner,
    previewOwner,
    (unknownId) => {
      if (view === environmentView() && !popoutOwner.owns(unknownId)) {
        void chatApi.syncConversation(unknownId).catch(() => {})
      }
    },
  ))
  const [interactionInbox] = useState(() => createRunInteractionInbox({
    confirmTool: api.chatConfirmToolCall,
    respondConsent: api.chatRespondSessionConsent,
  }))
  const interactionSnapshot = useSyncExternalStore(
    interactionInbox.subscribe,
    interactionInbox.getSnapshot,
    interactionInbox.getSnapshot,
  )
  const executionRevision = useSyncExternalStore(
    executionOwner.subscribe,
    executionOwner.getRevision,
  )
  const [assistantStreamStatsByMessageId, setAssistantStreamStatsByMessageId] =
    useState<Record<string, AssistantStreamStats>>({})
  const [sidebarRefreshKey, setSidebarRefreshKey] = useState(0)
  const [workspaceRefreshKey, setWorkspaceRefreshKey] = useState(0)
  const [optimisticSidebarConversations, setOptimisticSidebarConversations] =
    useState<ConversationListItem[]>([])
  const [generatingConversationIds, setGeneratingConversationIds] = useState<ReadonlySet<string>>(
    () => new Set(),
  )
  const {
    marks: conversationRunMarks,
    recordOutcome: recordRunOutcome,
    clearMark: clearRunMark,
    markConversationRead,
  } = useConversationRunMarks(
    chatView === 'conversation' && !conversationOccupied ? currentConversation?.id : undefined,
  )
  const [popoutNotice, setPopoutNotice] = useState<string | null>(null)
  useEffect(() => { setExclusiveConversationIds(popoutConversationIds) }, [popoutConversationIds])
  const [sidebarProfileRefreshKey, setSidebarProfileRefreshKey] = useState(0)
  // 欢迎页的输入上下文由一个 owner 管理；首次发送时统一落到新会话。
  const {
    value: {
      providerId: draftProviderId,
      model: draftModel,
      knowledgeBaseIds: draftKnowledgeBaseIds,
      forceKnowledgeSearch: draftForceKnowledgeSearch,
      additionalDirectories: draftAdditionalDirectories,
      thinkingLevel: draftThinkingLevel,
      webSearchMode: draftWebSearchMode,
      replyModels: draftReplyModels,
      agentRuntime: draftAgentRuntime,
      worktree: draftWorktree,
    },
    applyDefaults,
    resetConversationContext: resetComposerDraftContext,
    setters: composerDraftSetters,
  } = useComposerDraft(() => ({
    providerId: '',
    model: '',
    thinkingLevel: localChoices ? loadLastThinkingLevel() : null,
    agentRuntime: localChoices ? loadLastAgentRuntime() ?? BUILTIN_AGENT_RUNTIME : BUILTIN_AGENT_RUNTIME,
  }), projectDevelopment)
  const [skills, setSkills] = useState<SkillMeta[]>([])
  const [devicesOpen, setDevicesOpen] = useState<{ initialBot?: BotEndpoint; inbox?: boolean } | null>(null)
  // 给只建一次的 controller 回调读当前语言用，免得把 uiLang 塞进它们的依赖而重建。
  const uiLangRef = useRef(uiLang)
  uiLangRef.current = uiLang
  // 工具目录 / MCP 开关 / 审批策略 / 供应商能力表（apiFormat 用于判断内置搜索能不能选）。
  const {
    enabledTools,
    mcpServers,
    webSearchEnabled,
    providerApiFormats,
    providerOAuthTypes,
    providerBaseUrls,
    enabledToolCount,
    toolDiscoveryPending,
    toolsDisabledReason,
    toolsRequested,
    approvalPolicy,
    disabledSkillIds,
    refresh: refreshToolIndicator,
    setApprovalPolicy: handleApprovalPolicyChange,
    toggleMcpServer: handleToggleMcpServer,
  } = useChatToolIndicator({
    onSettingsChange,
    projectId: currentConversation
      ? (currentConversation.bot_id ?? currentConversation.botId) ? null : currentConversation.project_id ?? currentConversation.projectId
      : selectedProject?.id,
  })
  // Hook 执行失败：非阻断警告条。ponytail: 只留最新一条 —— Hook 是旁路观测，
  // 堆一个可滚动的失败列表没有对应的用户动作。
  const [hookWarning, setHookWarning] = useState<ChatHookPayload | null>(null)
  const [protocolVersionMismatch, setProtocolVersionMismatch] = useState(false)
  const [imageViewer, setImageViewer] = useState<{ item: ChatImageViewerItem; conversationId: string | null } | null>(null)
  const activeImageViewerItem =
    chatView === 'conversation'
    && !conversationOccupied
    && imageViewer
    && imageViewer.conversationId === (currentConversation?.id ?? null)
      ? imageViewer.item
      : null
  // 导入的对话：CLI 那边是否已经有新内容（ADR-0002）。只提示，不同步。
  const [importedHistoryStale, setImportedHistoryStale] = useState(false)
  const currentConversationIdRef = useRef<string | null>(null)
  // 始终指向最新 currentConversation。消息操作 handler（编辑/删除/重发）借此读取最新会话，
  // 而无需把 currentConversation 列进 useCallback 依赖——否则每次切模型/思考等级（currentConversation
  // 换引用）这些 handler 都换身份，打穿 MessageBubble 的 memo 导致全列表重渲（公式 remount 闪烁）。
  const currentConversationRef = useRef(currentConversation)
  currentConversationRef.current = currentConversation

  const refreshSidebar = useCallback(() => {
    setSidebarRefreshKey((key) => key + 1)
  }, [])

  const {
    contextState,
    contextLoading,
    contextError,
    resetContext,
    compactingConversationIds,
    markConversationCompacting,
    animateClearBoundaryId,
    refreshContextStats,
    refreshCurrent: handleRefreshContext,
    compressConversation,
    clearCurrent: handleClearContext,
  } = useConversationContext({ currentConversation, currentConversationIdRef, setCurrentConversation, refreshSidebar })
  const contextCompressing = currentConversation
    ? compactingConversationIds.has(currentConversation.id)
    : false

  useEffect(() => {
    const id = currentConversation?.id
    if (!id) {
      setImportedHistoryStale(false)
      return
    }
    let cancelled = false
    void chatApi
      .importedHistoryStale(id)
      .then((stale) => {
        if (!cancelled) setImportedHistoryStale(stale)
      })
      // 检查不了就当没过期——这只是个提示，不该因为它报错打断打开对话。
      .catch(() => {
        if (!cancelled) setImportedHistoryStale(false)
      })
    return () => {
      cancelled = true
    }
  }, [chatApi, currentConversation?.id])
  const streamErrorsRef = useRef<Record<string, string>>({})
  const settingsRef = useRef<SettingsShellHandle>(null)
  // A 合帧（render coalescing）：高频 stream/tool/subagent/userprompt 事件不再每条都同步
  // setState 重渲，而是把"待显示的快照"记到 ref，用 requestAnimationFrame 每帧最多 flush 一次。

  useEffect(() => onChatImageViewerOpen((item) => {
    setImageViewer({ item, conversationId: currentConversationRef.current?.id ?? null })
  }), [])

  useEffect(() => {
    const activeId = currentConversation?.id ?? null
    setImageViewer((current) => {
      if (!current) return null
      if (chatView !== 'conversation' || conversationOccupied || current.conversationId !== activeId) return null
      return current
    })
  }, [chatView, conversationOccupied, currentConversation?.id])

  const generatingConversationIdsRef = useRef<Set<string>>(new Set())
  const syncGeneratingConversationIds = useCallback(() => {
    const next = new Set([
      ...executionOwner.activeConversationIds(),
      ...previewOwner.streamingConversationIds(),
      ...interactionInbox.getSnapshot().pendingToolConversationIds,
    ])
    const previous = generatingConversationIdsRef.current
    if (previous.size === next.size && [...previous].every((id) => next.has(id))) return
    generatingConversationIdsRef.current = next
    setGeneratingConversationIds(next)
  }, [executionOwner, interactionInbox, previewOwner])

  useEffect(() => executionOwner.subscribe(syncGeneratingConversationIds), [executionOwner, syncGeneratingConversationIds])
  useEffect(() => interactionInbox.subscribe(syncGeneratingConversationIds), [interactionInbox, syncGeneratingConversationIds])

  // These hooks retain the latest callbacks internally, so their commands can be
  // used by earlier lifecycle handlers without a second Chat-level ref bridge.
  const messageQueue = useMessageQueue({
    onCompactContext: (conversation) => compressConversation(conversation.id),
    onSendMessage: async (content, attachments, { conversationOverride, botDirectReplyTo }) => {
      const result = await sendController.send({ content, attachments, queuedConversation: conversationOverride, botDirectReplyTo })
      return result.composerAccepted
    },
    onRestoreToComposer: (message) => {
      const targetId = message.conversationId
      if (targetId && (targetId !== currentConversationIdRef.current || !hasActiveComposerForDraft(draftKey(targetId)))) {
        mergeTextIntoComposerDraft(
          draftKey(targetId),
          message.content,
          message.attachments,
          message.botDirectReply,
        )
        return
      }
      insertTextIntoComposer(message.content, message.attachments)
      const activeId = targetId ?? currentConversationIdRef.current
      if (message.botDirectReply && activeId) {
        updateComposerDraft(draftKey(activeId), draft => ({ ...draft, botDirectReply: message.botDirectReply }))
      }
    },
    onPendingChange: (conversationId, pending) => {
      void chatApi.setGoalUserQueuePending(conversationId, pending).catch((err) => {
        console.error('Failed to sync goal user queue pending state:', err)
      })
    },
  })
  const queueCommands = messageQueue.commands
  const handleStopCompression = useCallback(() => {
    const id = currentConversationIdRef.current
    if (id) void chatApi.cancelStream(id).catch((err) => console.error('Failed to stop compaction:', err))
  }, [chatApi])
  const handleCompressContext = useCallback(async () => {
    const conversation = currentConversationRef.current
    if (!conversation || compactingConversationIds.has(conversation.id)) return
    queueCommands.enqueueCompact(conversation.id)
    if (!executionOwner.snapshot(conversation.id).inFlight && !previewOwner.isStreaming(conversation.id)) {
      await queueCommands.drain(conversation)
    }
  }, [compactingConversationIds, executionOwner, previewOwner, queueCommands])

  const { drainExternalSends, wakeAfterRun } = useExternalSendQueue({
    onEnterConversationView: () => {
      if (!tasksLeaveGuardRef.current) {
        setChatView('conversation')
        return true
      }
      return requestTasksLeave().then((allowed) => {
        if (allowed) setChatView('conversation')
        return allowed
      })
    },
    onImportConversation: (messages, attachmentPaths) =>
      importExternalConversation(messages, attachmentPaths),
    onSendMessage: (content, attachments, options) =>
      handleSendMessage(content, attachments, options),
    onError: setStreamError,
  })

  const [closedAsyncQuestions, setClosedAsyncQuestions] = useState<Record<string, string[]>>({})

  // B：彻底把一个会话从所有本地乐观/in-flight/快照状态中剔除（ghost 清理）。
  // 不触碰 currentConversation/route，由调用方按场景决定。
  const dropConversationLocally = useCallback((conversationId: string) => {
    warmConversationCache.forget(conversationId)
    forgetChatReadingPosition(conversationId, readScope)
    delete streamErrorsRef.current[conversationId]
    interactionInbox.observe({ kind: 'drop', conversationId })
    previewOwner.drop(conversationId)
    executionOwner.observe({ kind: 'drop', conversationId })
    // 排队消息与旁路提问临时会话一并清理，避免删除对话后遗留内存记录或后台流。
    queueCommands.clearConversation(conversationId)
    clearSideAskSession(sideAskSessionKeyFor(conversationId))
    setClosedAsyncQuestions((previous) => {
      if (!(conversationId in previous)) return previous
      const next = { ...previous }
      delete next[conversationId]
      return next
    })
    setOptimisticSidebarConversations((items) => items.filter((item) => item.id !== conversationId))
    syncGeneratingConversationIds()
  }, [executionOwner, interactionInbox, previewOwner, queueCommands, readScope, syncGeneratingConversationIds, warmConversationCache])

  const setStreamErrorForConversation = useCallback((conversationId: string, error: string) => {
    if (view !== environmentView()) return
    if (error) {
      streamErrorsRef.current[conversationId] = error
    } else {
      delete streamErrorsRef.current[conversationId]
    }
    if (currentConversationIdRef.current === conversationId) {
      setStreamCoarse({ streamError: error })
    }
  }, [view])

  const applyConversation = useCallback((conversation: Conversation | null, replacingRetained = false) => {
    const current = currentConversationRef.current
    if (
      conversation
      && current
      && conversation.id === current.id
      && !replacingRetained
      && conversation.revision < current.revision
    ) {
      return
    }
    // 兜底网：后端已在所有返回 Conversation 的命令出口剥离 model_messages/api_messages
    // （strip_transcripts_for_frontend），所以正常路径到这里已是轻量副本。这里再剥一次，确保
    // 任何遗漏/未来新增的后端出口都不会把这两份前端永不读的转录留进 React state。后端回放读盘
    // 上完整副本，不受影响。
    if (conversation?.messages) {
      for (const m of conversation.messages) {
        if (m.role !== 'assistant') continue
        m.model_messages = undefined
        m.modelMessages = undefined
        m.api_messages = undefined
        m.apiMessages = undefined
      }
    }
    setCurrentConversation((previous) => {
      if (replacingRetained && conversation && previous && conversation.revision <= previous.revision
        && previous.history_source !== conversation.history_source) return conversation
      if (conversation && previous?.id === conversation.id
        && (conversation.revision < previous.revision || (conversation.revision === previous.revision
          && isPartialConversation(conversation) && !isPartialConversation(previous)))) return previous
      return conversation && keepNewerConversationTitle(
        keepNewerContextMeasurement(keepNewerTodoState(conversation, previous), previous),
        previous,
      )
    })
  }, [])


  const loadInputHistory = useCallback(async () => {
    const current = currentConversationRef.current
    if (!current) return null
    const lease = captureConversationNavigation()
    try {
      const complete = await chatApi.getConversation(current.id)
      if (!isCurrentConversationNavigation(lease) || currentConversationIdRef.current !== current.id) return null
      return complete.messages
        .filter(message => message.role === 'user' && !isBotSyntheticUserMessage(message.content)
          && !botDirectMessageRef(message.botDirectMessage ?? message.bot_direct_message))
        .map(message => message.content)
    } catch (error) {
      if (isCurrentConversationNavigation(lease) && currentConversationIdRef.current === current.id) {
        setStreamErrorForConversation(current.id, '读取输入历史失败，请重试。')
      }
      console.error('Failed to load input history:', error)
      return null
    }
  }, [chatApi, setStreamErrorForConversation])

  const readingAnchor = useCallback((id: string) =>
    readingWindowAnchor(id, previewOwner.summary(id)?.messageId), [previewOwner])
  const readDisplayWindow = useCallback((id: string) =>
    chatApi.getConversationWindow(id, readingAnchor(id), { markViewed: true }), [chatApi, readingAnchor])

  useLayoutEffect(() => () => {
    if (view === environmentView()) {
      // StrictMode replays setup on a new editor without changing its
      // connection. The parent owns final disposal of the window store.
      if (readScope !== environmentReadScope()) warmConversationCache.clear()
      return
    }
    const last = currentConversationRef.current
    const stable = last && last.id !== resumingIdRef.current && !popoutOwner.owns(last.id)
      && !executionOwner.snapshot(last.id).inFlight
    warmConversationCache.retire(stable ? last : null)
  }, [view, readScope, warmConversationCache, executionOwner, popoutOwner])

  const rememberDisplayedConversation = useCallback(() => {
    const leaving = currentConversationRef.current
    if (!leaving || leaving.id === resumingIdRef.current || popoutOwner.owns(leaving.id)) return
    const { id } = leaving
    const epoch = executionOwner.turnEpoch(id)
    warmConversationCache.remember(leaving, readingAnchor(id), executionOwner.snapshot(id).inFlight
      ? () => executionOwner.snapshot(id).inFlight && executionOwner.turnEpoch(id) === epoch
      : undefined)
  }, [executionOwner, popoutOwner, readingAnchor, warmConversationCache])

  const reconcilingPopoutsRef = useRef(false)
  const occupyConversationInMain = useCallback((
    conversationId: string,
    source?: Conversation | ConversationListItem | null,
    options?: { syncRoute?: boolean },
  ) => {
    if (currentConversationRef.current?.id !== conversationId) rememberDisplayedConversation()
    invalidateConversationTransition()
    resumingIdRef.current = null
    setResumingId(null)
    currentConversationIdRef.current = conversationId
    const current = currentConversationRef.current
    const next = current?.id === conversationId
      ? stripConversationMessages(current)
      : emptyPopoutConversation(conversationId, source ?? (current?.id === conversationId ? current : null))
    applyConversation(next)
    warmConversationCache.forget(conversationId)
    interactionInbox.observe({ kind: 'drop', conversationId })
    previewOwner.drop(conversationId)
    syncGeneratingConversationIds()
    if (getStreamCoarse().streaming) {
      setStreamCoarse({ streaming: false, streamFrozen: false, cancelling: false })
    }
    if (options?.syncRoute !== false) {
      setHash(conversationHash(conversationId))
    }
  }, [applyConversation, interactionInbox, previewOwner, rememberDisplayedConversation, syncGeneratingConversationIds, warmConversationCache])

  /** 后台异步结果只能更新它发起时所属的会话，不能把用户后来打开的会话顶掉。 */
  const applyConversationIfCurrent = useCallback((expectedId: string, conversation: Conversation) => {
    if (currentConversationIdRef.current !== expectedId) return false
    applyConversation(conversation)
    return true
  }, [applyConversation])

  // 纯元数据更新（模型 / 思考等级 / 知识库挂载等）：合并后端返回的新元数据，但**保留现有
  // messages 数组引用**。否则每条消息都变成新对象，击穿 MessageBubble/ChatMarkdown 的 memo，
  // 历史消息里的 LaTeX 会整屏重渲闪一下。这类更新后端不会改 messages，沿用旧引用安全。
  const applyConversationMeta = useCallback((updated: Conversation) => {
    setCurrentConversation((prev) => {
      if (!prev || prev.id !== updated.id || updated.revision < prev.revision) return prev
      return mergeConversationMetadata(prev, updated)
    })
  }, [])

  const patchAgentTodoState = useCallback((nextState: AgentTodoState, revision?: number) => {
    setCurrentConversation((prev) => prev ? patchTodoState(prev, nextState, revision) : prev)
  }, [])

  const patchAgentPlanState = useCallback((nextState: AgentPlanState) => {
    setCurrentConversation((prev) => prev
      ? { ...prev, agent_plan_state: nextState, agentPlanState: nextState }
      : prev)
  }, [])

  const patchGoalState = useCallback((nextState: GoalState | null) => {
    setCurrentConversation((prev) => prev
      ? { ...prev, goal_state: nextState ?? undefined, goalState: nextState ?? undefined }
      : prev)
  }, [])

  const freezeStreamSnapshot = useCallback((conversationId: string): boolean => {
    const frozen = previewOwner.freeze(conversationId)
    syncGeneratingConversationIds()
    return frozen
  }, [previewOwner, syncGeneratingConversationIds])

  /** Freeze the visible preview until the committed conversation contains its answer.
   * The external store can flush before the conversation's React state update.
   */
  const settleStreamingPreview = useCallback((conversationId: string) => {
    previewOwner.complete(conversationId, {
      kind: 'persisted',
      committedMessages: currentConversationRef.current?.messages ?? [],
    })
  }, [previewOwner])

  const restoreStreamingPreview = useCallback((conversationId: string | null) => {
    previewOwner.activate(conversationId)
    interactionInbox.activate(conversationId)
    if (!conversationId) {
      setStreamCoarse({ streamError: '' })
      return
    }
    setStreamCoarse({ streamError: streamErrorsRef.current[conversationId] ?? '' })
  }, [interactionInbox, previewOwner])

  // One view reset for every navigation path that actually leaves a conversation.
  // Background execution remains owned by executionOwner and is not cancelled here.
  const clearDisplayedConversation = useCallback(() => {
    resumingIdRef.current = null
    setResumingId(null)
    currentConversationIdRef.current = null
    setImageViewer(null)
    applyConversation(null)
    restoreStreamingPreview(null)
  }, [applyConversation, restoreStreamingPreview])

  useEffect(() => {
    previewOwner.attach()
    return () => {
      previewOwner.dispose()
      resetGroups()
    }
  }, [previewOwner])

  const clearStreamSnapshot = useCallback((conversationId: string | null) => {
    if (!conversationId) return
    interactionInbox.observe({ kind: 'drop', conversationId })
    previewOwner.drop(conversationId)
    syncGeneratingConversationIds()
  }, [interactionInbox, previewOwner, syncGeneratingConversationIds])

  const activeAgentRuntime = useMemo(
    () => (currentConversation && !projectDevelopment?.target.agentRuntime
      ? normalizeAgentRuntime(currentConversation) : draftAgentRuntime),
    [currentConversation, draftAgentRuntime, projectDevelopment],
  )
  const usesExternalRuntime = activeAgentRuntime.kind === 'external' && !!activeAgentRuntime.externalAgentId
  const usesChatRuntime = activeAgentRuntime.kind === 'chat'
  const {
    savingSelection,
    changeModel: handleModelChange,
    changeThinkingLevel: handleThinkingLevelChange,
    setWebSearchMode: handleSetWebSearchMode,
    changeReplyModels: handleChangeReplyModels,
    changeKnowledgeBaseIds: handleChangeKnowledgeBaseIds,
    changeAdditionalDirectories: handleChangeAdditionalDirectories,
    toggleForceKnowledgeSearch: handleToggleForceKnowledgeSearch,
    changeRuntime: handleRuntimeChange,
    changeExternalModel: handleExternalModelChange,
    changeExternalSandbox: handleExternalSandboxChange,
    changeExternalPreset: handleExternalPresetChange,
    persistApprovedExternalSandbox,
    editGoal: handleEditGoal,
    pauseGoal: handlePauseGoal,
    resumeGoal: handleResumeGoal,
    cancelGoal: handleCancelGoal,
  } = useConversationMetaMutations({
    currentConversationRef,
    activeAgentRuntime,
    draft: composerDraftSetters,
    draftForceKnowledgeSearch,
    applyConversationMeta,
    applyConversationIfCurrent,
    setStreamErrorForConversation,
  })
  // 底栏模式胶囊：内置 Agent = Act/Goal/Plan；Kivio Chat 无此胶囊；本地 CLI = 沙盒档位。
  // CLI 没有档位时返回空表 → 胶囊隐藏。
  const { agents: detectedExternalAgents, status: agentScanStatus } = useExternalAgents(
    currentConversation?.id ?? null, true, usesExternalRuntime ? activeAgentRuntime.externalAgentId : null,
  )
  const activeExternalAgent = detectedExternalAgents.find((agent) => agent.id === activeAgentRuntime.externalAgentId)
  const activeAgentPlanMode = currentConversation?.agent_plan_state?.mode
    ?? currentConversation?.agentPlanState?.mode
    ?? 'act'
  const currentGoal = currentConversation?.goal_state ?? currentConversation?.goalState
  const visibleGoal = composerGoal(currentGoal, currentConversation?.messages ?? [])
  const goalActive = !!currentGoal && !['completed', 'cancelled'].includes(currentGoal.status)
  const newDraftTarget = useMemo(() => ({
    projectId: selectedProject?.id, setId: selectedSet?.id,
  }), [selectedProject?.id, selectedSet?.id])
  const newDraftTargetRef = useRef(newDraftTarget)
  useLayoutEffect(() => { newDraftTargetRef.current = newDraftTarget }, [newDraftTarget])
  const goalDraft = useGoalDraft(currentConversation?.id, newDraftTarget)
  const composerModes = useMemo(
    () => derivePermissionModes({
      target: 'composer',
      agentRuntime: activeAgentRuntime,
      agents: detectedExternalAgents,
    }),
    [activeAgentRuntime, detectedExternalAgents],
  )
  const dshCustomPresets = useDshCustomPresets(activeAgentRuntime)
  const composerPresets = useMemo(
    () => deriveDshPresetModes(activeAgentRuntime, dshCustomPresets),
    [activeAgentRuntime, dshCustomPresets],
  )
  const activeProviderId = currentConversation && !currentConversationIsBlank
    ? currentConversation.provider_id
    : draftProviderId
  const activeModel = currentConversation && !currentConversationIsBlank
    ? currentConversation.model
    : draftModel
  const activeThinkingLevel = currentConversation?.thinking_level
    ?? currentConversation?.thinkingLevel
    ?? draftThinkingLevel
  // 会话级三态联网搜索（任务 07-23）：会话显式模式优先 → 记住的全局默认（上次选择）
  // → 全局 nativeTools.webSearch 开关。这样选一次内置即成为所有新对话的默认。
  const requestedWebSearchMode = useMemo<WebSearchMode>(() => {
    if (currentConversation && !currentConversationIsBlank) {
      const explicit = currentConversation.webSearchMode ?? currentConversation.web_search_mode
      if (explicit) return explicit
    } else if (draftWebSearchMode) {
      return draftWebSearchMode
    }
    const remembered = loadLastWebSearchMode()
    if (remembered) return remembered
    return webSearchEnabled ? 'third_party' : 'off'
  }, [currentConversation, currentConversationIsBlank, draftWebSearchMode, webSearchEnabled])
  const activeWebSearchMode = resolveProviderWebSearchMode(requestedWebSearchMode, providerOAuthTypes[activeProviderId ?? ''])
  const activeBuiltinWebSearchSupported = useMemo(
    () => builtinWebSearchSupported(
      providerApiFormats[activeProviderId ?? ''],
      providerBaseUrls[activeProviderId ?? ''],
      providerOAuthTypes[activeProviderId ?? ''],
    ),
    [providerApiFormats, providerBaseUrls, providerOAuthTypes, activeProviderId],
  )
  // 多模型一问多答（任务 06-30）：当前生效的多答模型集（会话级持久 reply_models，欢迎页用草稿）。
  const activeReplyModels = useMemo<ModelRef[]>(
    () => (currentConversation && !currentConversationIsBlank
      ? currentConversation.reply_models ?? currentConversation.replyModels ?? []
      : draftReplyModels),
    [currentConversation, currentConversationIsBlank, draftReplyModels],
  )
  const storedActiveSkillId = currentConversation
    ? currentConversation.active_skill_id ?? currentConversation.activeSkillId ?? null
    : null
  const conversationProject = useMemo<{ id: string; name: string } | null>(() => {
    const id = currentConversation?.project_id ?? currentConversation?.projectId ?? null
    if (!id) return null
    return { id, name: currentConversation?.folder ?? '' }
  }, [currentConversation?.project_id, currentConversation?.projectId, currentConversation?.folder])
  const currentAssistantSnapshot =
    currentConversation?.assistant_snapshot ?? currentConversation?.assistantSnapshot ?? null
  const availableSkills = useMemo(
    () => skills.filter((skill) => !disabledSkillIds.includes(skill.id)),
    [disabledSkillIds, skills],
  )
  const enabledSkills = useMemo(() => skillsForExpert(availableSkills, currentAssistantSnapshot), [availableSkills, currentAssistantSnapshot])
  const slashSkills = useMemo(
    () => enabledSkills.map((skill) => ({
      id: skill.id,
      name: skill.name,
      description: skill.description,
      argumentHint: skill.argumentHint ?? skill.argument_hint ?? undefined,
      disableModelInvocation: skill.disableModelInvocation ?? skill.disable_model_invocation,
    })),
    [enabledSkills],
  )
  const effectiveSkillId = useMemo(() => {
    if (
      storedActiveSkillId
      && enabledSkills.some((skill) => skill.id === storedActiveSkillId)
    ) {
      return storedActiveSkillId
    }
    return null
  }, [enabledSkills, storedActiveSkillId])
  const effectiveSkill = useMemo(
    () => enabledSkills.find((skill) => skill.id === effectiveSkillId) ?? null,
    [effectiveSkillId, enabledSkills],
  )
  const effectiveSkillRecommendedTools = useMemo(
    () => skillRecommendedTools(effectiveSkill),
    [effectiveSkill],
  )


  const currentAssistantId =
    currentConversation?.assistant_id
    ?? currentConversation?.assistantId
    ?? currentAssistantSnapshot?.id
    ?? null

  const toolStatusHint = useMemo(() => deriveToolStatusHint({
    toolsDisabledReason,
    enabledToolCount,
    toolsRequested,
    effectiveSkillId,
    recommendedTools: effectiveSkillRecommendedTools,
    unavailableRecommendedTools: findUnavailableRecommendedTools(
      effectiveSkillRecommendedTools, enabledTools, toolDiscoveryPending,
    ),
  }), [
    effectiveSkillId, effectiveSkillRecommendedTools, enabledToolCount, enabledTools,
    toolDiscoveryPending, toolsDisabledReason, toolsRequested,
  ])

  const sendDisabledReason = effectiveSkillRecommendedTools.length > 0 ? toolStatusHint : ''

  // Navigation owns the route/load/popout commit lease. The page supplies only
  // its display effects and the Tauri read adapter; no hook is wired back via ref.
  const navigation = useMemo(() => createChatNavigationController({
    newDraftTarget: () => newDraftTargetRef.current,
    currentConversation: () => currentConversationRef.current,
    currentConversationId: () => currentConversationIdRef.current,
    knownConversationRevision: knownChatConversationRevision,
    isResumingConversation: id => resumingIdRef.current === id,
    supportsPopouts,
    listPopouts: popoutOwner.list,
    readConversation: readDisplayWindow,
    readConversationWindow: async (conversationId, preview, anchorMessageId) => {
      if (anchorMessageId) return chatApi.getConversationWindow(conversationId, anchorMessageId, { markViewed: true })
      if (!warmConversationCache.has(conversationId)) return readDisplayWindow(conversationId)
      const lease = captureConversationNavigation()
      const cached = await warmConversationCache.get(conversationId, chatApi.syncConversation, preview)
      if (!isCurrentConversationNavigation(lease)) throw new Error('Conversation selection changed')
      if (cached) {
        if (cached.revision >= knownChatConversationRevision(conversationId)) return cached
        warmConversationCache.forget(conversationId)
      }
      return readDisplayWindow(conversationId)
    },
    readHistoryPage: chatApi.getConversationPage,
    showHistoryPage: applyConversation,
    isConversationInFlight: (conversationId) => executionOwner.snapshot(conversationId).inFlight,
    prepareNewConversation: () => {
      rememberDisplayedConversation()
      setSelectedProject(null)
      setSelectedSet(null)
      setAssistantStreamStatsByMessageId({})
      resetComposerDraftContext()
      clearDisplayedConversation()
      resetContext()
    },
    clearEmptyChat: () => {
      setAssistantStreamStatsByMessageId({})
      setStreamError('')
    },
    requestClearChat: async (conversationId) => {
      const busy = () => executionOwner.snapshot(conversationId).inFlight || previewOwner.isStreaming(conversationId)
      if (busy()) return 'busy'
      const t = i18n[uiLangRef.current]
      const confirmed = await confirmDialog({ message: t.chatClearChatConfirm, confirmLabel: t.dialogClear, danger: true })
      if (!confirmed) return 'cancelled'
      // 对话框不冻结页面：等待期间可能已开始新一轮回复。
      return busy() ? 'busy' : 'confirmed'
    },
    deleteConversation: async (conversationId) => { await chatApi.deleteConversation(conversationId) },
    cancelDeletedRun: async (conversationId) => { await chatApi.cancelStream(conversationId) },
    finalizeDeletedChat: (conversationId, clearCurrentView) => {
      dropConversationLocally(conversationId)
      clearRunMark(conversationId)
      if (clearCurrentView) {
        setAssistantStreamStatsByMessageId({})
        resetContext()
        clearDisplayedConversation()
      }
      refreshSidebar()
    },
    reportClearError: setStreamErrorForConversation,
    showHistoryTarget: (conversation, messageId) => {
      applyConversation(conversation)
      setMessageFocus({ messageId })
    },
    reportHistoryError: (conversationId, message) => {
      setHistoryLoadError(message ? { conversationId, message } : null)
    },
    reportConversationChanged: () => {
      notifyError(uiLangRef.current === 'zh'
        ? '对话仍在更新，请重新打开。'
        : 'The conversation is still updating. Open it again to retry.')
    },
    focusPopout: (conversationId) => { void chatApi.focusConversationPopout(conversationId) },
    occupyPopout: (conversationId) => {
      const path = hashPath()
      const onConversationRoute = getRouteConversationId() !== null || path === 'chat' || path === ''
      occupyConversationInMain(conversationId, currentConversationRef.current, {
        syncRoute: !reconcilingPopoutsRef.current || onConversationRoute,
      })
    },
    releasePoppedOut: (conversationId) => {
      previewOwner.drop(conversationId)
      warmConversationCache.forget(conversationId)
      interactionInbox.observe({ kind: 'drop', conversationId })
      syncGeneratingConversationIds()
    },
    syncReturnedPopout: async (conversationId) => {
      try {
        await chatApi.syncConversation(conversationId)
      } catch (error) {
        console.error('Failed to synchronize returned popout conversation:', error)
      }
    },
    prepareSelection: (focusMessageId, fresh, focusReasoning) => {
      setImageViewer(null)
      if (fresh) {
        setAssistantStreamStatsByMessageId({})
        setHookWarning(null)
      }
      setMessageFocus(focusMessageId ? { messageId: focusMessageId, reasoning: focusReasoning } : null)
    },
    showConversation: (conversation, { renderRequestId, selection, focusMessageId, focusReasoning, retained }) => {
      if (currentConversationRef.current?.id !== conversation.id) rememberDisplayedConversation()
      const replacingRetained = !retained && resumingIdRef.current === conversation.id
      if (replacingRetained && currentConversationRef.current?.title !== conversation.title) refreshSidebar()
      if (!retained) warmConversationCache.forget(conversation.id)
      resumingIdRef.current = retained ? conversation.id : null
      // The external preview store and React history must commit to the same conversation.
      flushSync(() => {
        setResumingId(resumingIdRef.current)
        currentConversationIdRef.current = conversation.id
        applyConversation(conversation, replacingRetained)
        if (renderRequestId > 0) setConversationRenderRequestId(renderRequestId)
        restoreStreamingPreview(conversation.id)
        if (selection) {
          markConversationRead(conversation.id)
          setMessageFocus(focusMessageId ? { messageId: focusMessageId, reasoning: focusReasoning } : null)
        }
        else setStreamCoarse({ cancelling: false })
      })
    },
    resetConversation: () => {
      rememberDisplayedConversation()
      clearDisplayedConversation()
    },
    discardConversation: (conversationId, error, selection) => {
      console.error('Failed to load conversation:', error)
      dropConversationLocally(conversationId)
      if (
        currentConversationIdRef.current === conversationId
        || (!selection && currentConversationIdRef.current === null)
      ) {
        clearDisplayedConversation()
      }
      refreshSidebar()
      setStreamError(error.message)
    },
  }), [chatApi,
    applyConversation, clearDisplayedConversation, clearRunMark,
    dropConversationLocally, executionOwner, interactionInbox, markConversationRead, occupyConversationInMain, popoutOwner,
    previewOwner, readDisplayWindow, rememberDisplayedConversation, refreshSidebar, resetComposerDraftContext, resetContext, restoreStreamingPreview,
    setStreamErrorForConversation, supportsPopouts, syncGeneratingConversationIds, warmConversationCache,
  ])

  const {
    settingsRoute,
    openPluginSection,
    syncConversationRoute,
    syncOnboardingRoute,
    openEmbeddedSettings,
    openChatSettings: handleOpenChatSettings,
    openAssistantCenter,
    openSkillCenter,
    openExtensionsItem,
  } = useChatRouting({
    onViewChange: setChatView,
    onLoadConversation: navigation.loadRouteConversation,
    onResetConversation: navigation.resetRouteConversation,
    onLeaveConversation: navigation.leaveConversation,
    currentConversationIdRef,
    tasksLeaveGuardRef,
    requestTasksLeave,
  })
  const extensionsActive = extensionsNavItemForView(chatView)

  const updateExperience = useChatUpdateExperience({
    chatView,
    onOpenSettingsTab: openEmbeddedSettings,
  })
  const { markOnboardingFinished } = updateExperience

  const handleOnboardingExit = useCallback(() => {
    markOnboardingFinished()
    setChatView('conversation')
    syncConversationRoute(null)
  }, [markOnboardingFinished, syncConversationRoute])

  const reloadConversation = navigation.reloadConversation
  const handleSelectConversation = navigation.selectConversation
  const reconcilePopouts = useCallback((previous: ReadonlySet<string>, next: ReadonlySet<string>) => {
    reconcilingPopoutsRef.current = true
    try {
      return navigation.reconcilePopouts(previous, next)
    } finally {
      reconcilingPopoutsRef.current = false
    }
  }, [navigation])

  const loadDefaultModel = useCallback(async () => {
    try {
      const settings = await getSettingsCached()
      if (view !== environmentView() || readScope !== environmentReadScope()) return
      if (!localChoices) {
        const projects = settings.chat?.composerDefaults?.projects
        setHostProjects(current => JSON.stringify(current) === JSON.stringify(projects) ? current : projects)
      }
      const last = localChoices ? loadLastModel() : null
      const preferred = resolvePreferredChatModel({
        providers: settings.providers || [],
        last,
        storedChat: settings.defaultModels?.chat ?? { providerId: '', model: '' },
        legacyChat: {
          providerId: settings.chatProviderId || '',
          model: settings.chatModel || '',
        },
        lens: {
          providerId: settings.lens?.providerId || '',
          model: settings.lens?.model || '',
        },
        translator: {
          providerId: settings.translatorProviderId || '',
          model: settings.translatorModel || '',
        },
      })
      applyDefaults({
        ...preferred,
        agentRuntime: (localChoices && loadLastAgentRuntime()) || hostRuntime(settings.chat),
        thinkingLevel: localChoices ? loadLastThinkingLevel() : asThinkingLevel(settings.chat?.composerDefaults?.thinkingLevel),
      })
      // 聊天里选过的模型才写回 settings，避免把 Lens/翻译回落误当成 Chat 默认。
      const stored = settings.defaultModels?.chat
      if (
        last
        && last.providerId === preferred.providerId
        && last.model === preferred.model
        && (stored?.providerId !== last.providerId || stored?.model !== last.model)
      ) {
        void persistLastChatModelToSettings(last.providerId, last.model)
      }
    } catch {
      // No synthetic model when the host is unavailable. The picker owns retry.
    }
  }, [applyDefaults, localChoices, view, readScope])

  useEffect(() => {
    if (!localChoices || !view.environmentId) return
    // Publish the host desktop's own choices only. Never persist a remote client's localStorage.
    const timer = window.setTimeout(async () => {
      if (view !== environmentView()) return
      try {
        const defaults = desktopComposerDefaults(loadLastThinkingLevel())
        const settings = await getSettingsCached()
        if (view !== environmentView()) return
        const saved = settings.chat?.composerDefaults
        if (!saved && !defaults.runtime && !defaults.thinkingLevel && !Object.keys(defaults.projects ?? {}).length) return
        if (sameComposerDefaults(saved, defaults)) return
        await updateSettingsCached(current => ({
          ...current, chat: { ...current.chat, composerDefaults: defaults },
        }))
      } catch { /* A failed mirror must not block a local draft. */ }
    }, 300)
    return () => window.clearTimeout(timer)
  }, [draftAgentRuntime, draftThinkingLevel, localChoices, localProject, view])

  const skillProjectCwdRef = useRef('')
  const skillLoadEpochRef = useRef(0)
  const localSkillsCacheRef = useRef<Map<string, { session: number; skills: SkillMeta[]; fetchedAt: number }>>(new Map())
  const loadSkills = useCallback(async (reload = false, force = false) => {
    const epoch = ++skillLoadEpochRef.current
    const id = currentConversationIdRef.current
    if (!isTauriRuntime()) { setSkills([]); return }
    const active = currentConversationRef.current
    const botScope = active?.bot_id ?? active?.botId ?? null
    const projectScope = active ? (active.project_id ?? active.projectId ?? null) : null
    const scope = botScope
      ? `bot:${botScope}`
      : projectScope
        ? `project:${projectScope}`
        : `global:${skillProjectCwdRef.current}`
    const cacheKey = JSON.stringify([readScope, view.environmentId, scope])
    const cacheStore = readScope > 0 ? sessionSkillsCache : localSkillsCacheRef.current
    if (force) {
      invalidateSkillsCache(readScope, localSkillsCacheRef.current)
    } else if (!reload) {
      const cached = cacheStore.get(cacheKey)
      if (cached && Date.now() - cached.fetchedAt < SKILLS_CACHE_TTL_MS) {
        setSkills(cached.skills)
        return
      }
    }
    try {
      const result = id
        ? await api.chatSessionSkills(id, reload)
        : await api.chatSkillsList(undefined, skillProjectCwdRef.current || undefined)
      if (
        epoch !== skillLoadEpochRef.current
        || id !== currentConversationIdRef.current
        || readScope !== environmentReadScope()
        || view !== environmentView()
      ) return
      if (!result.success) throw new Error(result.error || i18n[uiLang].chatSkillListLoadFailed)
      const normalized = result.skills.map(normalizeSkill)
      rememberSkillsCache(cacheStore, cacheKey, readScope, normalized)
      setSkills(normalized)
    } catch (err) {
      if (reload) throw err
      if (
        epoch === skillLoadEpochRef.current
        && id === currentConversationIdRef.current
        && readScope === environmentReadScope()
        && view === environmentView()
      ) setSkills([])
      console.error('Failed to load chat skills:', err)
    }
  }, [currentConversationIdRef, readScope, uiLang, view])
  const handleReloadSkills = useCallback(() => loadSkills(true, true), [loadSkills])

  useEffect(() => {
    void loadDefaultModel()
    if (!localChoices) return subscribeSettings(() => { void loadDefaultModel() })
  }, [loadDefaultModel, localChoices])

  const onReturnedToConversation = useCallback(() => {
    void loadSkills(false, true)
    void refreshToolIndicator()
  }, [loadSkills, refreshToolIndicator])

  const {
    releaseSettings,
    closeSettings: handleSettingsClose,
    runAfterLeavingSettings,
  } = useSettingsExit({
    chatView,
    setChatView,
    settingsRef,
    currentConversationIdRef,
    syncConversationRoute,
    onReturnedToConversation,
  })

  const runAfterLeavingEditors = useCallback((
    action: () => void,
    options?: { restoreCurrentRoute?: boolean },
  ) => {
    void flushNoteDraft()
    void flushAutomationDraft().catch(() => {})
    if (!tasksLeaveGuardRef.current) {
      runAfterLeavingSettings(action, options)
      return
    }
    void requestTasksLeave().then((allowed) => {
      if (allowed) runAfterLeavingSettings(action, options)
    })
  }, [requestTasksLeave, runAfterLeavingSettings])

  const handleSettingsChange = useCallback(() => {
    onSettingsChange()
    void loadDefaultModel()
    void loadSkills(false, true)
    void refreshToolIndicator()
    setSidebarProfileRefreshKey((key) => key + 1)
    setSidebarRefreshKey((key) => key + 1)
  }, [loadDefaultModel, loadSkills, onSettingsChange, refreshToolIndicator])

  useEffect(() => {
    if (!supportsPopouts) return
    void popoutOwner.list()
      .then((ids) => {
        if (view === environmentView()) setExclusiveConversationIds(ids)
      })
      .catch((err) => console.error('Failed to list conversation popouts:', err))
  }, [popoutOwner, supportsPopouts, view])

  useTauriEvent(api.onConversationPopoutsChanged, (payload) => {
    if (!supportsPopouts || view !== environmentView()) return
    const change = popoutOwner.changed(payload.conversationIds)
    setExclusiveConversationIds(change.next)
    void reconcilePopouts(change.previous, change.next)
  }, [reconcilePopouts, popoutOwner, supportsPopouts, view])

  useEffect(() => {
    if (!popoutNotice) return
    const timer = window.setTimeout(() => setPopoutNotice(null), 4000)
    return () => window.clearTimeout(timer)
  }, [popoutNotice])

  const finishStreamingRun = useCallback(
    async (payload: { reason?: string; conversationId?: string; runId?: string | null; turnEpoch?: number }) => {
      const conversationId = payload.conversationId ?? currentConversationIdRef.current
      if (!conversationId) return
      const terminalEpoch = payload.turnEpoch ?? executionOwner.turnEpoch(conversationId)
      const canCommit = () => view === environmentView() && executionOwner.turnEpoch(conversationId) === terminalEpoch
      const navigationLease = captureConversationNavigation()
      const canPresent = () => canCommit() && isCurrentConversationNavigation(navigationLease)
      if (!canCommit()) return
      interactionInbox.observe(payload.runId
        ? { kind: 'runTerminal', conversationId, runId: payload.runId }
        : { kind: 'drop', conversationId })
      const preservedPartial = payload.reason === 'error' ? freezeStreamSnapshot(conversationId) : false
      // 兜底：run 结束时压缩必然已终止；防御后端遗漏终止事件把"压缩中"状态卡死。
      markConversationCompacting(conversationId, false)
      if (payload.reason === 'error') {
        setStreamErrorForConversation(
          conversationId,
          streamErrorsRef.current[conversationId] || i18n[uiLangRef.current].chatReplyFailedRetry,
        )
      }
      if (currentConversationIdRef.current === conversationId) {
        try {
          await reloadConversation(conversationId, { force: true, canCommit: canPresent })
        } catch (error) {
          if (canPresent() && currentConversationIdRef.current === conversationId) {
            const message = error instanceof Error ? error.message : String(error)
            setStreamErrorForConversation(conversationId, `回复已结束，但会话回载失败；重新打开此会话重试：${message}`)
          }
        }
      }
      if (!canCommit()) return
      refreshSidebar()
      // The invoke owner already retired this local run before invoking the
      // terminal port. A new run may have started during the read, so never
      // retire execution again by bare conversation ID.
      if (!preservedPartial) settleStreamingPreview(conversationId)
      syncGeneratingConversationIds()
    },
    [view, executionOwner, freezeStreamSnapshot, interactionInbox, markConversationCompacting, refreshSidebar, reloadConversation, setStreamErrorForConversation, settleStreamingPreview, syncGeneratingConversationIds],
  )

  const finishExternalStreamingRun = useCallback((ready: Extract<StreamLifecycleResult, { kind: 'ready' }>) => {
    if (view !== environmentView()) return
    const { conversationId, reason, withdrawn } = ready.terminal
    const navigationLease = captureConversationNavigation()
    const canPresent = () => isCurrentConversationNavigation(navigationLease)
      && currentConversationIdRef.current === conversationId
      && !popoutOwner.owns(conversationId)
    void streamLifecycleOwner.settleExternalTerminal(
      ready.permit,
      // Reading is side-effect-free. A stale terminal must not call the
      // navigation helper, which applies its result before the run permit is
      // checked again.
      () => queueCommands.hasQueued(conversationId)
        ? chatApi.getConversation(conversationId)
        : canPresent() ? readDisplayWindow(conversationId) : Promise.resolve(null),
      (outcome) => {
        if (view !== environmentView()) return
        if (reason && !withdrawn) recordRunOutcome(conversationId, reason)
        const conversation = outcome.kind === 'loaded' ? outcome.value : null
        const loadError = outcome.kind === 'failed' ? outcome.error : null
        if (conversation && canPresent()) {
          applyConversation(conversation)
        }
        markConversationCompacting(conversationId, false)
        const preservePartial = reason === 'error' || Boolean(loadError)
        if (preservePartial) {
          if (!freezeStreamSnapshot(conversationId)) clearStreamSnapshot(conversationId)
        } else {
          // Same settle contract as the built-in path: judge "has the twin landed"
          // against the messages React has *committed* (`currentConversationRef`),
          // never against the list `applyConversation` just handed to setState.
          // The freshly loaded list always contains the twin, so passing it made
          // `complete` clear the live bubble synchronously (SyncLane) one frame
          // before the DefaultLane conversation update painted the twin — the
          // "live unmounted, twin not yet there" blank frame at run end.
          settleStreamingPreview(conversationId)
        }
        if (loadError && canPresent()) {
          setStreamErrorForConversation(
            conversationId,
            `回复已结束，但会话回载失败；重新打开此会话重试：${loadError.message}`,
          )
        } else if (reason === 'error' && canPresent()) {
          setStreamErrorForConversation(
            conversationId,
            streamErrorsRef.current[conversationId] || i18n[uiLangRef.current].chatReplyFailedRetry,
          )
        }
        refreshSidebar()
        syncGeneratingConversationIds()
        void queueCommands.settleAfterRun(conversationId, reason === 'error' ? null : conversation)
        void wakeAfterRun()
      },
    )
  }, [chatApi,
    view, applyConversation, clearStreamSnapshot, freezeStreamSnapshot, markConversationCompacting,
    popoutOwner, queueCommands, readDisplayWindow, recordRunOutcome, refreshSidebar, setStreamErrorForConversation, settleStreamingPreview,
    streamLifecycleOwner, syncGeneratingConversationIds, wakeAfterRun,
  ])

  // React 的权威消息提交后才清 live 预览；定时兜底和旧轮失效归 previewOwner。
  useEffect(() => {
    if (currentConversation) previewOwner.reconcile(currentConversation.id, currentConversation.messages)
  }, [currentConversation, previewOwner])

  const finishStreamingRunWithConversation = useCallback((
    conversationId: string,
    conversation: Conversation,
  ) => {
    recordChatConversationRevision(conversationId, conversation.revision)
    if (currentConversationIdRef.current === conversationId) {
      applyConversation(conversation)
    }
    interactionInbox.observe({ kind: 'drop', conversationId })
    settleStreamingPreview(conversationId)
    syncGeneratingConversationIds()
  }, [applyConversation, interactionInbox, settleStreamingPreview, syncGeneratingConversationIds])

  const settlementPorts = useMemo<Parameters<ReturnType<typeof createChatExecutionOwner>['finish']>[2]>(() => ({
      recordOutcome: (id, outcome) => {
        if (view === environmentView()) recordRunOutcome(id, outcome)
      },
      completeWithConversation: (id, conversation) => {
        if (view === environmentView()) finishStreamingRunWithConversation(id, conversation)
      },
      completeTerminal: finishStreamingRun,
      abandonPreview: (id) => {
        if (view !== environmentView()) return
        if (!freezeStreamSnapshot(id)) clearStreamSnapshot(id)
      },
      settleQueue: (id, conversation) => {
        if (view !== environmentView()) return
        const delivery = queueCommands.settleAfterRun(id, conversation)
        void wakeAfterRun()
        return delivery
      },
    }), [view, clearStreamSnapshot, finishStreamingRun, finishStreamingRunWithConversation, freezeStreamSnapshot, queueCommands, recordRunOutcome, wakeAfterRun])

  useTauriEvent(api.onPeerReview, kind => {
    const zh = uiLangRef.current === 'zh'
    publishNotice({
      id: 'peer-review',
      tone: 'info',
      message: kind === 'link' ? (zh ? '有设备连接请求待处理' : 'A device connection needs your approval')
        : (zh ? '有跨设备任务待审阅' : 'A task from a linked device needs your review'),
      actionLabel: zh ? '连接设置' : 'Connection settings',
      onAction: handleOpenChatSettings,
    })
  }, [handleOpenChatSettings])
  useTauriEvent(api.onChatProtocolIssue, ({ issue, conversationId, missingRunIds }) => {
    if (issue === 'version_mismatch') {
      setProtocolVersionMismatch(true)
      return
    }
    if (issue !== 'resync_required' || !conversationId) return
    if (missingRunIds?.length) {
      for (const runId of missingRunIds) {
        interactionInbox.observe({ kind: 'runTerminal', conversationId, runId })
      }
      const nowIdle = executionOwner.retireMissingRuns(conversationId, missingRunIds)
      if (nowIdle) {
        markConversationCompacting(conversationId, false)
        settleStreamingPreview(conversationId)
      }
      syncGeneratingConversationIds()
    }
    if (
      conversationId === currentConversationIdRef.current
      && resumingIdRef.current !== conversationId
      && !popoutOwner.owns(conversationId)
    ) {
      void reloadConversation(conversationId, { force: true })
    }
  }, [executionOwner, interactionInbox, markConversationCompacting, popoutOwner, reloadConversation, settleStreamingPreview, syncGeneratingConversationIds])

  useTauriEvent(api.onChatProtocolReset, () => {
    if (view !== environmentView()) return
    refreshSidebar()
    const activeId = currentConversationIdRef.current
    if (activeId && !popoutOwner.owns(activeId)) {
      void chatApi.syncConversation(activeId).catch(() => {})
    }
  }, [chatApi, popoutOwner, refreshSidebar, view])

  useTauriEvent(api.onScheduledTasksChanged, ({ run }) => {
    refreshSidebar()
    if (!run) return
    const conversationId = run.conversationId
    if (
      run.status === 'running'
      && conversationId
      && conversationId === currentConversationIdRef.current
      && resumingIdRef.current !== conversationId
      && !popoutOwner.owns(conversationId)
    ) {
      void reloadConversation(conversationId, { force: true })
    }
  }, [popoutOwner, refreshSidebar, reloadConversation])

  useTauriEvent(api.onChatStream, (payload) => {
      const poppedOut = popoutOwner.owns(payload.conversationId)
      // Popout ownership hides main-window display only. Execution identity
      // continues tracking every arm across ownership changes.
      const result = streamLifecycleOwner.receive(payload, { project: !poppedOut })
      const terminal = isStreamTerminal(payload)
      if (terminal) {
        interactionInbox.observe({
          kind: 'runTerminal', conversationId: payload.conversationId, runId: payload.runId,
        })
      } else if (payload.type === 'stream_attempt_discarded' && payload.toolIds.length > 0 && result.kind !== 'ignored') {
        interactionInbox.observe({
          kind: 'attemptDiscarded',
          conversationId: payload.conversationId,
          runId: payload.runId,
          toolIds: payload.toolIds,
        })
      }
      if (result.kind === 'ignored') return
      if (!poppedOut && result.kind === 'started') {
        interactionInbox.observe({
          kind: 'runStarted', conversationId: payload.conversationId, runId: payload.runId,
        })
        if (payload.snapshotPendingInteractions) {
          interactionInbox.reconcileRun(payload.conversationId, payload.runId, payload.snapshotPendingInteractions)
        }
        if (
          result.external
          && payload.conversationId === currentConversationIdRef.current
          && resumingIdRef.current !== payload.conversationId
        ) {
          void reloadConversation(payload.conversationId, { force: true })
        }
      }
      if (terminal || result.kind === 'started') syncGeneratingConversationIds()
      if (result.kind === 'ready') finishExternalStreamingRun(result)
  }, [finishExternalStreamingRun, interactionInbox, popoutOwner, reloadConversation, streamLifecycleOwner, syncGeneratingConversationIds])

  useTauriEvent(api.onChatTodo, (payload) => {
    const currentConversationId = currentConversationIdRef.current
    if (!currentConversationId || payload.conversationId !== currentConversationId) {
      return
    }
    patchAgentTodoState(payload.todoState, payload.revision)
  }, [patchAgentTodoState])

  useTauriEvent(api.onChatPlan, (payload) => {
    const currentConversationId = currentConversationIdRef.current
    if (!currentConversationId || payload.conversationId !== currentConversationId) {
      return
    }
    patchAgentPlanState(payload.planState)
  }, [patchAgentPlanState])

  useTauriEvent(api.onChatGoal, (payload) => {
    const currentConversationId = currentConversationIdRef.current
    if (!currentConversationId || payload.conversationId !== currentConversationId) return
    patchGoalState(payload.goalState)
  }, [patchGoalState])

  useTauriEvent(api.onChatTitle, ({ conversationId, revision, title }) => {
    if (currentConversationIdRef.current === conversationId && resumingIdRef.current !== conversationId) {
      setCurrentConversation((previous) => (
        previous && previous.id === conversationId
          ? patchConversationTitle(previous, title, revision)
          : previous
      ))
    }
    setOptimisticSidebarConversations((items) =>
      patchOptimisticConversationTitle(items, conversationId, title))
    refreshSidebar()
  }, [refreshSidebar])

  const refreshAgentMessages = useCallback((id: string) => {
    if (id !== currentConversationIdRef.current || popoutOwner.owns(id)) return
    const lease = captureConversationNavigation()
    void readDisplayWindow(id).then(updated => {
      if (isCurrentConversationNavigation(lease) && !popoutOwner.owns(id)) applyConversationIfCurrent(id, updated)
    }).catch(error => console.error('Failed to refresh agent messages:', error))
  }, [applyConversationIfCurrent, popoutOwner, readDisplayWindow])
  useTauriEvent(api.onChatSubagentIrc, message => {
    if (!message.observation) refreshAgentMessages(message.conversationId)
  }, [refreshAgentMessages])
  useTauriEvent(api.onChatSubagentActivity, refreshAgentMessages, [refreshAgentMessages])
  useTauriEvent(
    api.onChatConversationUpdated ?? (() => Promise.resolve(() => {})),
    ({ conversationId, revision }) => {
      warmConversationCache.forget(conversationId)
      if (
        conversationId !== currentConversationIdRef.current
        || popoutOwner.owns(conversationId)
        || resumingIdRef.current === conversationId
        || executionOwner.snapshot(conversationId).inFlight
      ) {
        return
      }
      if ((currentConversationRef.current?.revision ?? 0) < revision) {
        refreshAgentMessages(conversationId)
      }
    },
    [executionOwner, popoutOwner, refreshAgentMessages, warmConversationCache],
  )

  useTauriEvent(api.onChatHook, (payload) => {
    const currentConversationId = currentConversationIdRef.current
    if (!currentConversationId || payload.conversationId !== currentConversationId) {
      return
    }
    setHookWarning(payload)
  }, [])

  useTauriEvent(api.onChatTool, (payload) => {
      if (popoutOwner.owns(payload.conversationId)) return
      if (!executionOwner.allowsStreamPayload(payload)) return
      // 忽略 invoke 结束后的迟到 tool 事件，否则会重新 setStreaming(true) 卡死输入栏。
      if (!executionOwner.snapshot(payload.conversationId).inFlight) return
      if (!executionOwner.observe({ kind: 'runEvent', conversationId: payload.conversationId, runId: payload.runId })) return
      const result = previewOwner.projectDisplay({ kind: 'tool', payload })
      if (!result.accepted) return
      // 插话卡到了 = 那条「立刻引导」真的进了模型历史，现在才把它从队列里摘掉。
      // （在此之前它一直留着，好让「没赶上轮次边界」退化成运行结束后的自动发送。）
      if (result.confirmedQueueMessageId) {
        queueCommands.confirm(payload.conversationId, result.confirmedQueueMessageId)
      }
  }, [executionOwner, previewOwner, queueCommands])

  useTauriEvent(api.onChatQueuedTextsRestored, (payload) => {
    if (popoutOwner.owns(payload.conversationId)) return
    queueCommands.restoreClearedQueue(payload.conversationId, payload.texts)
  })

  // Live sub-agent progress is merged onto its spawning tool card.
  // 流状态行的瞬态一行字（上游重试等）：写进会话流快照，StreamStatusLine 每秒读。
  // 清除有两条路：后端显式 note=null，或正文/思考恢复流动（onChatStream 的 delta 分支）。
  useTauriEvent(api.onChatStatusNote, (payload) => {
    if (popoutOwner.owns(payload.conversationId)) return
    if (!executionOwner.snapshot(payload.conversationId).inFlight) return
    if (!executionOwner.allowsStreamPayload(payload)) return
    if (!executionOwner.observe({ kind: 'runEvent', conversationId: payload.conversationId, runId: payload.runId })) return
    previewOwner.projectDisplay({ kind: 'status', payload })
  })

  useTauriEvent(api.onChatSubagent, (payload) => {
      // An older spawn can still report while a newer parent run is active.
      const inFlight = executionOwner.snapshot(payload.parentConversationId).inFlight
      const matchesPreview = inFlight && previewOwner.matchesSubagent(payload)
      if (inFlight && matchesPreview
        && executionOwner.allowsStreamPayload({ conversationId: payload.parentConversationId, runId: payload.parentRunId })
        && executionOwner.observe({ kind: 'runEvent', conversationId: payload.parentConversationId, runId: payload.parentRunId })
        && previewOwner.projectDisplay({ kind: 'subagent', payload }).accepted) return
      if (currentConversationIdRef.current !== payload.parentConversationId) return
      setCurrentConversation((prev) => {
        if (!prev || prev.id !== payload.parentConversationId) return prev
        let changed = false
        const messages = prev.messages.map((message) => {
          const tools = messageToolCalls(message)
          const index = payload.parentToolCallId && payload.externalSessionId === undefined
            ? tools.findIndex(item => item.id === payload.parentToolCallId)
            : inFlight ? -1 : findSubagentToolIndex(tools, payload)
          if (index < 0) return message
          changed = true
          const nextTools = tools.map((item, i) => (
            i === index ? mergeSubagentProgress(item, payload) : item
          ))
          return { ...message, toolCalls: nextTools, tool_calls: nextTools }
        })
        return changed ? { ...prev, messages } : prev
      })
  }, [executionOwner, previewOwner])

  useTauriEvent(api.onChatUserPrompt, (payload) => {
      if (popoutOwner.owns(payload.conversationId)) return
      if (!executionOwner.snapshot(payload.conversationId).inFlight) return
      if (!executionOwner.observe({ kind: 'runEvent', conversationId: payload.conversationId, runId: payload.runId })) return
      if (executionOwner.allowsStreamPayload(payload)) previewOwner.projectDisplay({ kind: 'userPrompt', payload })
      // 同时排进「输入框上方」那张面板的队列：消息流里的那条只是痕迹，真正作答在面板上。
      interactionInbox.observe({ kind: 'userPromptRequested', payload })
  }, [executionOwner, interactionInbox, previewOwner])

  useTauriEvent(api.onChatUserPromptResolved, (payload) => {
    interactionInbox.observe({ kind: 'userAnswered', ...payload })
  }, [interactionInbox])

  /** 本地答复成功后立即收起；上游撤回也经同一个队列入口清理。 */
  const dismissPendingUserPrompt = useCallback((conversationId: string, runId: string, interactionId: string) => {
    interactionInbox.observe({ kind: 'userAnswered', conversationId, runId, interactionId })
  }, [interactionInbox])

  useTauriEvent(api.onChatToolConfirm, (payload) => {
    if (popoutOwner.owns(payload.conversationId)) return
    if (!executionOwner.snapshot(payload.conversationId).inFlight) return
    if (!executionOwner.observe({ kind: 'runEvent', conversationId: payload.conversationId, runId: payload.runId })) return
    const queued = interactionInbox.observe({ kind: 'toolRequested', payload })
    if (queued && currentConversationIdRef.current === payload.conversationId) {
      // 计划卡一出现就在右侧栏摊开整份计划 —— 卡片上那块小灰框读不完。
      if (isPlanApproval(payload) && payload.argumentsPreview?.trim()) {
        requestDockMarkdownPreview({ title: '计划', text: payload.argumentsPreview })
      }
    }
  }, [executionOwner, interactionInbox, popoutOwner])

  useTauriEvent(api.onChatToolConfirmWithdraw, (payload) => {
    interactionInbox.observe({ kind: 'toolWithdrawn', ...payload })
  }, [interactionInbox])

  const resolvePendingToolConfirm = useCallback(async (
    interactionId: string,
    approved: boolean,
    always = false,
    permissionMode: string | null = null,
  ): Promise<boolean> => interactionInbox.respondTool({ interactionId, approved, always, permissionMode }), [interactionInbox])

  useTauriEvent(api.onChatSessionConsent, (payload) => {
    if (popoutOwner.owns(payload.conversationId)) return
    if (!executionOwner.snapshot(payload.conversationId).inFlight) return
    if (!executionOwner.observe({ kind: 'runEvent', conversationId: payload.conversationId, runId: payload.runId })) return
    interactionInbox.observe({ kind: 'consentRequested', payload })
  }, [executionOwner, interactionInbox, popoutOwner])

  useTauriEvent(api.onChatSessionConsentResolved, (payload) => {
    interactionInbox.observe({ kind: 'consentResolved', ...payload })
  }, [interactionInbox])

  const resolvePendingSessionConsent = useCallback((granted: boolean): Promise<boolean> => (
    interactionInbox.respondConsent(granted)
  ), [interactionInbox])

  useEffect(() => {
    const conversationId = currentConversation?.id
    if (!conversationId) return
    // 已弹出的会话:主窗只渲染占位卡、不渲染消息,run 边沿事件足够;
    // sync 会把该会话的运行快照(可能数百 KB)白拉到主窗协议状态里。
    if (conversationOccupied) return
    // Retained windows already started a replay when navigation displayed them.
    if (resumingIdRef.current === conversationId) return
    void chatApi.syncConversation(conversationId).catch((error) => {
      console.error('Failed to synchronize chat protocol state:', error)
    })
  }, [chatApi, currentConversation?.id, conversationOccupied])

  useEffect(() => {
    currentConversationIdRef.current = currentConversation?.id ?? null
  }, [currentConversation?.id])

  useRefreshContextOnSettingsChange(chatView === 'conversation' && !conversationOccupied ? currentConversation : null, refreshContextStats)

  useEffect(() => {
    let cancelled = false
    let unlisten: (() => void) | undefined

    api.onOpenSettings(() => {
      if (cancelled) return
      const path = hashPath()
      if (!path.startsWith('chat')) return
      if (chatView === 'settings') {
        openEmbeddedSettings()
        return
      }
      runAfterLeavingEditors(() => openEmbeddedSettings())
    }).then((dispose) => {
      if (cancelled) {
        dispose()
      } else {
        unlisten = dispose
      }
    }).catch(() => {})
    return () => {
      cancelled = true
      unlisten?.()
    }
  }, [chatView, openEmbeddedSettings, runAfterLeavingEditors])


  useEffect(() => {
    if (!isTauriRuntime()) return
    let cancelled = false
    void getSettingsCached().then((settings) => {
      if (cancelled) return
      if (settings.onboardingStatus === 'pending' && !isChatOnboardingRoute(hashPath())) {
        syncOnboardingRoute()
      }
    }).catch((err) => {
      console.error('Failed to check onboarding status:', err)
    })
    return () => {
      cancelled = true
    }
  }, [syncOnboardingRoute])

  useEffect(() => {
    let cancelled = false
    let unlisten: (() => void) | undefined

    api.onChatOpenConversation(async (payload) => {
      if (cancelled || !payload.conversationId) return
      if (tasksLeaveGuardRef.current && !await requestTasksLeave() || cancelled) return
      setChatView('conversation')
      void navigation.openConversation(payload.conversationId, { reload: payload.reload })
      refreshSidebar()
    }).then((dispose) => {
      if (cancelled) dispose()
      else unlisten = dispose
    }).catch(err => console.error(err))

    return () => {
      cancelled = true
      unlisten?.()
    }
  }, [navigation, refreshSidebar, requestTasksLeave])

  const handleConversationFirstCommit = useCallback((conversationId: string, requestId: number) => {
    window.requestAnimationFrame(() => {
      completeConversationTransition(conversationId, requestId)
    })
  }, [])

  const handleNewConversation = useCallback(async () => {
    if (tasksLeaveGuardRef.current && !await requestTasksLeave()) return
    navigation.startNewConversation()
  }, [navigation, requestTasksLeave])

  // 任务页「通过对话创建」：开新对话并把请求预填进输入框，由 Agent 用 schedule action=create / automation action=upsert 完成。
  const handleCreateTaskByChat = useCallback(async (prompt: string) => {
    if (tasksLeaveGuardRef.current && !await requestTasksLeave()) return
    navigation.startNewConversation()
    updateComposerDraft(draftKey(null), (draft) => ({ ...draft, input: prompt }))
  }, [navigation, requestTasksLeave])

  const handleClearChat = useCallback(async () => {
    await navigation.clearCurrentChat()
  }, [navigation])

  const assistantIdentity = useMemo(() => ({
    activeProviderId,
    activeModel,
    projectId: selectedProject?.id ?? null,
    projectName: selectedProject?.name,
    setId: selectedSet?.id ?? null,
  }), [activeModel, activeProviderId, selectedProject?.id, selectedProject?.name, selectedSet?.id])

  const {
    startAssistantChat: handleStartAssistantChat,
    startBuilderChat: handleStartBuilderChat,
    applyAssistant: handleApplyAssistant,
    selectAssistant: handleSelectAssistant,
  } = useAssistantActions({
    currentConversationRef,
    navigation,
    identity: assistantIdentity,
    welcomeKnowledgeBaseIds: draftKnowledgeBaseIds,
    refreshSidebar,
    refreshContextStats,
    applyConversationIfCurrent,
    setStreamErrorForConversation,
    setAssistantStreamStatsByMessageId,
  })

  const ensureConversationForAgentPlan = useCallback(async (
    creation: ReturnType<typeof navigation.beginConversationCreation> | null,
  ) => {
    if (currentConversation) return currentConversation
    if (!creation) throw new Error('缺少创建会话的导航意图')
    let conversation = await chatApi.createConversation(
      activeProviderId || undefined,
      activeModel || undefined,
      selectedProject?.name,
      selectedProject?.id ?? null,
      undefined,
      selectedSet?.id ?? null,
    )
    requireCurrentView(view)
    if (!agentRuntimesEqual(normalizeAgentRuntime(conversation), draftAgentRuntime)) {
      conversation = await chatApi.setAgentRuntime(conversation.id, draftAgentRuntime)
    }
    refreshSidebar()
    navigation.commitCreatedConversation(creation, conversation)
    return conversation
  }, [chatApi, activeModel, activeProviderId, currentConversation, draftAgentRuntime, navigation, refreshSidebar, selectedProject?.id, selectedProject?.name, selectedSet?.id, view])

  const handleAgentPlanModeChange = useCallback(async (mode: AgentPlanMode) => {
    const creation = currentConversation ? null : navigation.beginConversationCreation()
    let targetConversationId = currentConversation?.id ?? null
    try {
      const conversation = await ensureConversationForAgentPlan(creation)
      requireCurrentView(view)
      targetConversationId = conversation.id
      const updated = await chatApi.setAgentPlanMode(conversation.id, mode)
      applyConversationIfCurrent(conversation.id, updated)
      void refreshContextStats(updated.id)
      refreshSidebar()
    } catch (err) {
      console.error('Failed to update agent plan mode:', err)
      if (targetConversationId) {
        setStreamErrorForConversation(
          targetConversationId,
          typeof err === 'string' ? err : (err as Error).message || 'Plan 模式切换失败',
        )
      } else if (creation && navigation.isConversationCreationCurrent(creation)) {
        setStreamError(typeof err === 'string' ? err : (err as Error).message || 'Plan 模式切换失败')
      }
    }
  }, [chatApi, applyConversationIfCurrent, currentConversation, ensureConversationForAgentPlan, navigation, refreshContextStats, refreshSidebar, setStreamErrorForConversation, view])

  const handleSelectProject = useCallback((project: ChatProject | null) => {
    composerDraftSetters.resetProject()
    setSelectedProject(project)
    setSelectedSet(null)
    setAssistantStreamStatsByMessageId({})
    rememberDisplayedConversation()
    clearDisplayedConversation()
    syncConversationRoute(null)
    setStreamError('')
  }, [clearDisplayedConversation, composerDraftSetters, rememberDisplayedConversation, syncConversationRoute])

  const handleSelectSet = useCallback((set: ChatSet | null) => {
    composerDraftSetters.resetProject()
    setSelectedSet(set)
    setSelectedProject(null)
    setAssistantStreamStatsByMessageId({})
    rememberDisplayedConversation()
    clearDisplayedConversation()
    syncConversationRoute(null)
    setStreamError('')
  }, [clearDisplayedConversation, composerDraftSetters, rememberDisplayedConversation, syncConversationRoute])

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (chatView === 'settings') return
      const mod = e.metaKey || e.ctrlKey
      if (!mod) return
      if (e.key === 'n' || e.key === 'N') {
        e.preventDefault()
        void handleNewConversation()
      }
      if (e.key === 'k' || e.key === 'K') {
        e.preventDefault()
        setSearchOpen((open) => !open)
      }
      const sideAskMod = isMac ? (e.metaKey && !e.ctrlKey) : (e.ctrlKey && !e.metaKey)
      if (
        sideAskMod
        && (e.key === 'e' || e.key === 'E')
        && !e.altKey
        && !e.shiftKey
        && chatView === 'conversation'
        && !conversationOccupied
        && !searchOpen
        && !activeImageViewerItem
      ) {
        const target = e.target as HTMLElement | null
        if (target?.closest('.xterm') || document.querySelector('dialog[open], [role="dialog"]')) return
        e.preventDefault()
        requestDockSideAsk({ toggleIfActive: true })
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [activeImageViewerItem, chatView, conversationOccupied, handleNewConversation, searchOpen])

  const applyAssistantStreamStats = useCallback((updatedConv: Conversation) => {
    const lastAssistant = [...updatedConv.messages]
      .reverse()
      .find((message) => message.role === 'assistant')
    const snapshot = previewOwner.timing(updatedConv.id)
    if (!lastAssistant || !snapshot?.startedAt) return

    const elapsedSec = Math.max((Date.now() - snapshot.startedAt) / 1000, 0.1)
    const streamedText = `${snapshot.content}${snapshot.reasoning ? `\n${snapshot.reasoning}` : ''}`
    const tokenEstimate = estimateTokens(
      streamedText.trim().length > 0
        ? streamedText
        : `${lastAssistant.content}${lastAssistant.reasoning ? `\n${lastAssistant.reasoning}` : ''}`,
    )
    const stats: AssistantStreamStats = {
      messageId: lastAssistant.id,
      tokensPerSec: tokenEstimate / elapsedSec,
      reasoningDurationMs: snapshot.reasoningDurationMs,
      reasoningDurationMsBySegmentId: snapshot.reasoningDurationMsBySegmentId,
    }
    setAssistantStreamStatsByMessageId((prev) => ({
      ...prev,
      [lastAssistant.id]: stats,
    }))
  }, [previewOwner])

  const presentSendEvent = useCallback((event: SendPresentationEvent) => {
    if (event.kind === 'created') {
      const createdProjectId = event.conversation.project_id ?? event.conversation.projectId ?? ''
      migrateSideAskSession(
        sideAskSessionKeyFor(null, createdProjectId),
        sideAskSessionKeyFor(event.conversation.id),
      )
      event.creation?.commit(event.conversation)
      return
    }
    if (event.kind === 'updated') {
      applyConversationIfCurrent(event.conversation.id, event.conversation)
      return
    }
    if (event.kind === 'rejected') {
      if (event.conversationId) {
        setStreamErrorForConversation(event.conversationId, event.error.message)
      } else if (event.creation?.isCurrent()
        || (!event.creation && currentConversationIdRef.current === event.startingConversationId)) {
        setStreamError(event.error.message || '创建对话失败')
      }
      return
    }
    if (event.kind === 'started') {
      const { conversation, content, attachments } = event
      setOptimisticSidebarConversations((items) => [
        optimisticConversationListItem(
          conversation, content, attachments.map((attachment) => attachment.name),
        ),
        ...items.filter((item) => item.id !== conversation.id),
      ])
      syncGeneratingConversationIds()
      if (currentConversationIdRef.current === conversation.id) {
        setStreamErrorForConversation(conversation.id, '')
        setHookWarning(null)
      }
      return
    }
    if (event.kind === 'settled') {
      syncGeneratingConversationIds()
      return
    }
    const { conversationId, outcome } = event
    if (outcome.kind === 'persisted') {
      if (currentConversationIdRef.current === conversationId) {
        applyAssistantStreamStats(outcome.conversation)
        setOptimisticSidebarConversations((items) =>
          settleOptimisticConversationListItems(items, conversationId, outcome.conversation))
        applyConversation(outcome.conversation)
      }
      refreshSidebar()
      return
    }
    if (outcome.kind === 'unconfirmed') {
      setOptimisticSidebarConversations(items => settleOptimisticConversationListItems(items, conversationId, null))
      refreshSidebar()
      return
    }
    console.error('Failed to send message:', outcome.error)
    const keptConversation = outcome.kind === 'persisted_error' ? outcome.conversation : null
    if (keptConversation && currentConversationIdRef.current === conversationId) {
      applyConversation(keptConversation)
    }
    setOptimisticSidebarConversations((items) =>
      settleOptimisticConversationListItems(items, conversationId, keptConversation))
    if (keptConversation) refreshSidebar()
    setStreamErrorForConversation(conversationId, outcome.error.message || '发送失败')
    if (!freezeStreamSnapshot(conversationId)) clearStreamSnapshot(conversationId)
  }, [
    applyAssistantStreamStats, applyConversation, applyConversationIfCurrent,
    clearStreamSnapshot, freezeStreamSnapshot, refreshSidebar,
    setStreamErrorForConversation, syncGeneratingConversationIds,
  ])

  // ---------- Right Dock ----------
  const awaitingTarget = useAwaitingInitialTarget(currentConversation?.id ?? null)
  const dock = useRightDock({
    awaitingTarget,
    conversationId: currentConversation?.id ?? null,
    projectId: currentConversation ? conversationProject?.id ?? null : selectedProject?.id ?? null,
    agentRuntimeKind: activeAgentRuntime.kind,
    worktreePath: currentConversation?.worktree?.path,
  })
  const {
    open: dockOpen,
    workdir: dockWorkdir,
    toggle: handleToggleDock,
    openGit: handleOpenDockGit,
    openTasks: handleOpenDockTasks,
  } = dock

  const dockProjectId = currentConversation ? conversationProject?.id : selectedProject?.id
  const draftRoot = selectedProject?.root_path ?? selectedProject?.rootPath
  const repositories = useProjectRepositories(
    dockProjectId ? (!currentConversation && draftRoot ? draftRoot : dockWorkdir) : '',
    !currentConversation || (dockOpen && ['files', 'git', 'pulls', 'terminal'].includes(dock.tab)),
    JSON.stringify([dockProjectId, currentConversation?.id, activeAgentRuntime.kind, activeAgentRuntime.externalAgentId]),
  )

  const sendController = useMemo(() => createChatSendController({
    executionOwner,
    previewOwner,
    persistence: chatApi,
    settlementPorts,
    presentation: {
      currentConversationId: () => currentConversationIdRef.current,
      beginCreation: () => {
        const permit = navigation.beginConversationCreation()
        return {
          isCurrent: () => navigation.isConversationCreationCurrent(permit),
          commit: (conversation) => navigation.commitCreatedConversation(permit, conversation),
        }
      },
      present: presentSendEvent,
    },
  }), [chatApi, executionOwner, navigation, previewOwner, settlementPorts, presentSendEvent])

  const handleSendMessage = useCallback(async (
    content: string,
    attachments: PendingAttachment[] = [],
    options: SendMessageOptions = {},
  ) => {
    const target = options.conversationOverride ?? currentConversation
    const transition = getConversationTransitionSnapshot()
    if (!options.forceNewConversation && !options.conversationOverride && transition.loading
      && transition.targetConversationId !== currentConversationIdRef.current) return false
    if (!options.forceNewConversation && target && resumingIdRef.current === target.id) return false
    const attachmentSkillId = resolveSendSkillId(
      enabledSkills,
      options.skillId !== undefined ? options.skillId : options.forceNewConversation ? null : effectiveSkillId,
      usesChatRuntime,
    )
    const result = await sendController.send({
      content,
      attachments,
      preparation: {
        conversation: options.conversationOverride ?? currentConversation,
        override: Boolean(options.conversationOverride),
        forceNew: Boolean(options.forceNewConversation),
        providerId: activeProviderId,
        model: activeModel,
        groupOwner: selectedProject?.environmentId ?? selectedProject?.environment_id ?? selectedSet?.environmentId,
        projectName: selectedProject?.name ?? null,
        projectId: selectedProject?.id ?? null,
        setId: selectedSet?.id ?? null,
        draft: {
          agentRuntime: draftAgentRuntime,
          knowledgeBaseIds: currentConversation && !options.forceNewConversation
            ? [] : draftKnowledgeBaseIds,
          forceKnowledgeSearch: draftForceKnowledgeSearch,
          additionalDirectories: draftAdditionalDirectories,
          thinkingLevel: draftThinkingLevel,
          webSearchMode: draftWebSearchMode,
          rememberedWebSearchMode: loadLastWebSearchMode(),
          replyModels: draftReplyModels,
          worktree: draftWorktree,
          repository: repositories.relative,
        },
        providerOAuthTypes,
      },
      attachmentSkillId,
      disabledReason: sendDisabledReason,
      planMessageId: options.planMessageId,
      botDirectReplyTo: options.botDirectReplyTo,
      onPartialConversation: options.onPartialConversation,
      onAccepted: options.onAccepted,
    })
    return result.composerAccepted
  }, [
    activeModel, activeProviderId, currentConversation, draftAgentRuntime,
    draftKnowledgeBaseIds, draftForceKnowledgeSearch, draftAdditionalDirectories,
    draftThinkingLevel, draftReplyModels, draftWebSearchMode, draftWorktree, repositories.relative, providerOAuthTypes,
    effectiveSkillId, enabledSkills, usesChatRuntime, selectedProject?.id,
    selectedProject?.name, selectedProject?.environmentId, selectedProject?.environment_id, selectedSet?.id, selectedSet?.environmentId, sendDisabledReason, sendController,
  ])
  const handleSendMessageRef = useRef(handleSendMessage)
  handleSendMessageRef.current = handleSendMessage

  // 历史预置（Lens「在 AI 客户端继续」交接）：用最新 reactive 值（provider/model/project）创建带历史的新会话。
  // 插件市场“使用”：新建对话并发出开场消息；原有单入口插件仍兼容 Skill 绑定。
  // Skill 由会话的 activeSkillId 决定（后端在对话初始化时发现技能），不依赖本地 skills 列表是否已刷新。
  const handleMarketUse = useCallback(async (plugin: MarketPlugin) => {
    if (usesExternalRuntime || usesChatRuntime) {
      throw new Error(uiLang === 'zh' ? '请先切换到内置 Agent 模式，再使用插件。' : 'Switch to the built-in agent to use plugins.')
    }
    await loadSkills()
    requireCurrentView(view)
    const creation = navigation.beginConversationCreation()
    let conversation = await chatApi.createConversation(
      activeProviderId || undefined,
      activeModel || undefined,
      selectedProject?.name,
      selectedProject?.id ?? null,
      null,
      selectedSet?.id ?? null,
    )
    requireCurrentView(view)
    conversation = await chatApi.updateConversation(conversation.id, {
      title: plugin.manifest.name,
      activeSkillId: plugin.manifest.mainSkillId,
    })
    requireCurrentView(view)
    refreshSidebar()
    if (!navigation.commitCreatedConversation(creation, conversation)) return
    const accepted = await handleSendMessageRef.current(marketUsePrompt(plugin), [], {
      conversationOverride: conversation,
      skillId: null,
    })
    if (!accepted) throw new Error(uiLang === 'zh' ? '开场消息未发送，请在对话中重试。' : 'The first message was not sent. Retry in the conversation.')
  }, [chatApi,
    view, activeModel, activeProviderId, loadSkills, navigation, refreshSidebar,
    selectedProject?.id, selectedProject?.name, selectedSet?.id, uiLang, usesChatRuntime, usesExternalRuntime,
  ])

  const importExternalConversation = useCallback(async (
    messages: { role: string; content: string }[],
    attachmentPaths: string[],
  ): Promise<boolean> => {
    const creation = navigation.beginConversationCreation()
    try {
      const conversation = await chatApi.importExternalConversation(
        messages,
        attachmentPaths,
        activeProviderId || undefined,
        activeModel || undefined,
        selectedProject?.id ?? null,
      )
      refreshSidebar()
      navigation.commitCreatedConversation(creation, conversation)
      return true
    } catch (err) {
      console.error('Failed to import external conversation:', err)
      if (navigation.isConversationCreationCurrent(creation)) {
        setStreamError(typeof err === 'string' ? err : (err as Error).message || '导入对话失败')
      }
      return false
    }
  }, [chatApi, activeModel, activeProviderId, navigation, refreshSidebar, selectedProject?.id])

  const currentQueuedMessages = currentConversation
    ? messageQueue.queued[currentConversation.id] ?? NO_QUEUED_MESSAGES
    : NO_QUEUED_MESSAGES
  const runningSubmitMode = useRunningSubmitMode()
  const canSteerCurrentConversation =
    (!usesExternalRuntime || activeExternalAgent?.capabilities.steering === 'native')
    && activeReplyModels.length < 2
  const handleSendWhileRunning = useCallback((
    content: string,
    attachments: PendingAttachment[],
    botDirectReply?: BotDirectReplyQuote,
    mode?: 'queue' | 'steer',
  ) => {
    const conversation = currentConversationRef.current
    if (conversation) {
      queueCommands.sendWhileRunning(conversation, content, attachments, botDirectReply, {
        mode: mode ?? 'queue',
        canSteer: canSteerCurrentConversation,
      })
    }
  }, [canSteerCurrentConversation, queueCommands])

  const handleInsertQueuedMessage = useCallback(async (messageId: string) => {
    const conversation = currentConversationRef.current
    if (!conversation) return
    if (!generatingConversationIdsRef.current.has(conversation.id)) {
      await queueCommands.drain(conversation, messageId)
    } else if (canSteerCurrentConversation) {
      await queueCommands.steer(conversation.id, messageId)
    }
  }, [canSteerCurrentConversation, queueCommands])

  const currentConversationId = currentConversation?.id ?? ''
  const currentConversationMessages = currentConversation?.messages
  const enqueueAsyncQuestionReply = useCallback((conversation: Conversation, text: string) => {
    const queued = queueCommands.enqueue(conversation.id, text, [])
    if (!queued) throw new Error('答复未能发送，请重试')
    void queueCommands.drain(conversation)
  }, [queueCommands])
  const isAsyncQuestionTargetRunning = useCallback(
    (id: string) => generatingConversationIdsRef.current.has(id),
    [],
  )
  const getCurrentConversationForReply = useCallback(() => currentConversationRef.current, [])
  const externalClosedAsyncState = useMemo(
    () => [closedAsyncQuestions, setClosedAsyncQuestions] as const,
    [closedAsyncQuestions],
  )
  const asyncQuestionsValue = useAsyncQuestionsValue({
    conversationId: currentConversationId,
    messages: currentConversationMessages,
    getConversation: getCurrentConversationForReply,
    isRunning: isAsyncQuestionTargetRunning,
    sendWhileRunning: handleSendWhileRunning,
    enqueueAndDrain: enqueueAsyncQuestionReply,
    externalClosedState: externalClosedAsyncState,
  })

  const handleRemoveQueuedMessage = useCallback((messageId: string) => {
    const conversationId = currentConversationIdRef.current
    if (!conversationId) return
    queueCommands.remove(conversationId, messageId)
  }, [queueCommands])

  const handleRestoreQueuedMessage = useCallback((messageId: string) => {
    const conversationId = currentConversationIdRef.current
    if (!conversationId) return
    queueCommands.restoreToComposer(conversationId, messageId)
  }, [queueCommands])

  const handleExecuteAgentPlan = useCallback(async (messageId: string) => {
    const conversation = currentConversation
    if (!conversation) return
    if (executionOwner.snapshot(conversation.id).inFlight) {
      setStreamErrorForConversation(conversation.id, '该对话正在生成中，请稍后再试')
      return
    }

    try {
      await handleSendMessage('按这条计划开始执行。', [], {
        conversationOverride: conversation,
        planMessageId: messageId,
      })
    } catch (err) {
      console.error('Failed to execute agent plan:', err)
      setStreamErrorForConversation(
        conversation.id,
        typeof err === 'string' ? err : (err as Error).message || '执行计划失败',
      )
    }
  }, [
    currentConversation,
    executionOwner,
    handleSendMessage,
    setStreamErrorForConversation,
  ])

  const handleSendInteractivePrompt = useCallback((prompt: string) => {
    const trimmed = prompt.trim()
    const conversation = currentConversation
    if (!trimmed || !conversation) return
    if (executionOwner.snapshot(conversation.id).inFlight) {
      handleSendWhileRunning(trimmed, [])
      return
    }
    void handleSendMessage(trimmed, [], { conversationOverride: conversation })
  }, [
    currentConversation,
    executionOwner,
    handleSendMessage,
    handleSendWhileRunning,
  ])

  useEffect(() => {
    let cancelled = false
    const disposers: Array<() => void> = []
    const register = (p: Promise<() => void>) => {
      p.then((dispose) => {
        if (cancelled) dispose()
        else disposers.push(dispose)
      }).catch((err) => console.error(err))
    }

    // 外部发送（如 Lens 交接）的投递不依赖某个一次性事件的时序：
    // 任意可靠时机都主动从后端取走 pending（chat_take_external_sends 幂等，取空即 no-op）。
    void drainExternalSends()
    // 1) 后端就绪事件
    register(api.onChatExternalSendReady(() => {
      if (!cancelled) void drainExternalSends()
    }))
    // 2) 窗口获得焦点 —— 覆盖复用窗口被重新唤起、以及冷启动时就绪事件丢失的情况
    if (isTauriRuntime()) {
      register(
        getCurrentWindow().onFocusChanged(({ payload: focused }) => {
          if (!cancelled && focused) void drainExternalSends()
        }),
      )
    }

    return () => {
      cancelled = true
      disposers.forEach((dispose) => dispose())
    }
  }, [drainExternalSends])

  const {
    updateMessage: handleUpdateMessage,
    deleteMessage: handleDeleteMessage,
    rewindToMessage: handleRewindMessage,
    forkAtMessage: handleForkMessage,
    saveMessageToNote: handleSaveMessageToNote,
    setGroupSelection: handleSetGroupSelection,
    switchBranch: handleSwitchBranch,
  } = useMessageActions({
    currentConversationRef,
    navigation,
    applyConversationIfCurrent,
    applyConversationMeta,
    setStreamErrorForConversation,
    setAssistantStreamStatsByMessageId,
    refreshSidebar,
    refreshContextStats,
    lang: uiLang,
  })

  const presentRunCommandEvent = useCallback((event: RunCommandPresentationEvent) => {
    if (event.kind === 'truncated') {
      applyConversation(event.conversation)
      const removed = new Set(event.removedMessageIds)
      setAssistantStreamStatsByMessageId((prev) => Object.fromEntries(
        Object.entries(prev).filter(([id]) => !removed.has(id)),
      ))
      return
    }
    if (event.kind === 'started') {
      syncGeneratingConversationIds()
      if (currentConversationIdRef.current === event.conversationId) {
        setStreamErrorForConversation(event.conversationId, '')
      }
      return
    }
    if (event.kind === 'persisted') {
      if (currentConversationIdRef.current === event.conversationId) {
        applyAssistantStreamStats(event.conversation)
        applyConversation(event.conversation)
      }
      refreshSidebar()
      return
    }
    if (event.kind === 'failed') {
      setStreamErrorForConversation(event.conversationId, event.error.message)
      if (event.clearPreview) clearStreamSnapshot(event.conversationId)
      else syncGeneratingConversationIds()
      if (currentConversationIdRef.current === event.conversationId) {
        void reloadConversation(event.conversationId)
      }
      return
    }
    if (event.kind === 'rejected') {
      setStreamErrorForConversation(event.conversationId, event.error.message)
      return
    }
    syncGeneratingConversationIds()
  }, [
    applyAssistantStreamStats, applyConversation, clearStreamSnapshot,
    refreshSidebar, reloadConversation, setStreamErrorForConversation,
    syncGeneratingConversationIds,
  ])

  const runCommands = useMemo(() => createChatRunCommands({
    executionOwner,
    previewOwner,
    persistence: chatApi,
    settlementPorts,
    presentation: { present: presentRunCommandEvent },
  }), [chatApi, executionOwner, previewOwner, settlementPorts, presentRunCommandEvent])

  const handleRegenerateMessage = useCallback(async (messageId: string, newContent?: string) => {
    await runCommands.regenerate({
      conversation: currentConversationRef.current,
      messageId,
      newContent,
    })
  }, [runCommands])

  const handleReplyWithModel = useCallback(async (
    messageId: string, providerId: string, model: string,
  ) => {
    await runCommands.replyWithModel({
      conversation: currentConversationRef.current,
      messageId,
      providerId,
      model,
    })
  }, [runCommands])

  // 底栏档位只属于本地 CLI 沙盒；内置 Agent 的计划与目标走 /plan、/goal 命令。
  const handleComposerModeChange = useCallback(async (value: string) => {
    if (usesExternalRuntime) await handleExternalSandboxChange(value)
  }, [handleExternalSandboxChange, usesExternalRuntime])

  const handleCancelStream = useCallback(async () => {
    const conversationId = currentConversationIdRef.current
    if (
      !conversationId
      || getStreamCoarse().cancelling
      || !(executionOwner.snapshot(conversationId).inFlight || previewOwner.isStreaming(conversationId))
    ) {
      return
    }

    const result = await streamLifecycleOwner.cancelRun(
      conversationId,
      () => chatApi.cancelStream(conversationId),
    )
    if (result.kind === 'failed') {
      console.error('Failed to cancel chat stream:', result.error)
      syncGeneratingConversationIds()
      setStreamErrorForConversation(conversationId, result.error.message)
    }
    if (result.kind !== 'ignored' && result.kind !== 'superseded'
      && currentConversationIdRef.current === conversationId) setStreamCoarse({ cancelling: false })
  }, [chatApi, executionOwner, previewOwner, setStreamErrorForConversation, streamLifecycleOwner, syncGeneratingConversationIds])

  const storedMessages = currentConversation?.messages ?? EMPTY_MESSAGES
  const displayMessages = useMemo(() => {
    void executionRevision
    return executionOwner.overlayMessages(
      currentConversation?.id,
      storedMessages,
    )
  }, [executionOwner, executionRevision, currentConversation?.id, storedMessages])
  const displayMessageCount = displayMessages.length
  const lastDisplayMessageId = displayMessages[displayMessageCount - 1]?.id

  const activeBotId = currentConversation?.bot_id ?? currentConversation?.botId ?? null

  const showEmptyHero = chatView === 'conversation'
    && !conversationOccupied
    && !(activeAgentRuntime.kind === 'builtin' && goalDraft) && !goalActive
    && !activeBotId
    && !(currentConversation?.forked_from ?? currentConversation?.forkedFrom)
    && isEmptyChatPresentation(displayMessages.length, streamCoarse)

  // 输入栏是聊天主区里除 MessageList 外最大的常驻子树。把它的 slot 和对象值稳定下来，
  // 配合 InputBar 自身的 memo，侧栏/设置路由等无关状态变化不会再让输入栏重跑整棵树。
  const composerCurrentAssistant = useMemo(
    () => currentAssistantSnapshot
      ? { id: currentAssistantSnapshot.id, name: currentAssistantSnapshot.name }
      : null,
    [currentAssistantSnapshot],
  )
  const composerKnowledgeBaseIds = useMemo(
    () => currentConversation
      ? (currentConversation.knowledge_base_ids ?? currentConversation.knowledgeBaseIds ?? [])
      : draftKnowledgeBaseIds,
    [
      currentConversation,
      draftKnowledgeBaseIds,
    ],
  )
  const composerForceKnowledgeSearch = currentConversation
    ? (currentConversation.force_knowledge_search ?? currentConversation.forceKnowledgeSearch ?? false)
    : draftForceKnowledgeSearch
  const composerAdditionalDirectories = useMemo(
    () => currentConversation
      ? additionalDirectoriesOf(currentConversation)
      : draftAdditionalDirectories,
    [currentConversation, draftAdditionalDirectories],
  )
  const composerContextSlot = useMemo(
    () => (
      <ContextIndicator
        model={usesExternalRuntime ? activeAgentRuntime.externalModel : activeModel}
        providerId={usesExternalRuntime ? undefined : activeProviderId}
        contextState={contextState}
        sessionUsage={currentConversation?.history_usage}
        usageMessages={storedMessages}
        apiFormats={providerApiFormats}
        messageCount={displayMessageCount}
        lastMessageId={lastDisplayMessageId}
        loading={contextLoading}
        compressing={contextCompressing}
        generating={streamCoarse.streaming}
        error={contextError}
        usesExternalRuntime={usesExternalRuntime}
        externalAgentId={activeAgentRuntime.externalAgentId}
        onRefresh={handleRefreshContext}
        onCompress={handleCompressContext}
        onStopCompression={handleStopCompression}
        onClear={usesExternalRuntime ? undefined : handleClearContext}
        lang={uiLang}
      />
    ),
    [
      activeModel,
      activeProviderId,
      activeAgentRuntime.externalModel,
      contextCompressing,
      contextError,
      contextLoading,
      contextState,
      currentConversation?.history_usage,
      storedMessages,
      displayMessageCount,
      lastDisplayMessageId,
      handleClearContext,
      handleCompressContext,
      handleStopCompression,
      handleRefreshContext,
      providerApiFormats,
      streamCoarse.streaming,
      activeAgentRuntime.externalAgentId,
      uiLang,
      usesExternalRuntime,
    ],
  )

  const showDockTab = dock.showTab
  // Consume the requested panel only after the owning conversation and Bot match.
  useEffect(() => {
    const target = pendingPanel.current
    if (!target?.botPanel || target.environmentId !== view.environmentId) return
    if (!currentConversation) return
    pendingPanel.current = null
    if (target.id === activeBotId && target.homeConversationId === currentConversation.id) showDockTab(target.botPanel)
  }, [activeBotId, currentConversation, showDockTab, pendingPanel, view])

  // The backend resolves a saved conversation's skill directory itself.
  const draftSkillDirectory = currentConversation?.id ? '' : dockWorkdir
  useEffect(() => {
    skillProjectCwdRef.current = draftSkillDirectory
    void loadSkills()
  }, [currentConversation?.id, draftSkillDirectory, loadSkills])

  // Resolve project metadata only after switching to the owning host. The directory
  // contains a summary, which is never used as workspace authorization.
  const groupActions = useRef({ handleSelectProject, handleSelectSet, syncConversationRoute })
  useLayoutEffect(() => {
    groupActions.current = { handleSelectProject, handleSelectSet, syncConversationRoute }
  }, [handleSelectProject, handleSelectSet, syncConversationRoute])
  useEffect(() => {
    if (!view.primaryLocal && readScope <= 0) return
    let generation = 0
    const resolveProject = () => {
      const ticket = ++generation
      const hash = window.location.hash
      const group = getRouteGroup()
      if (!group) return
      const { projectId, setId } = group
      const target = environmentView()
      const lease = captureConversationNavigation()
      const current = () => generation === ticket && location.hash === hash && environmentView() === target
        && environmentReadScope() === readScope && isCurrentConversationNavigation(lease)
      const load = async () => {
        if (projectId) {
          const project = (await chatApi.getProjects()).find(item => item.id === projectId)
          if (!project) throw new Error('Project unavailable')
          if (current()) groupActions.current.handleSelectProject(project)
        } else {
          const set = (await chatApi.getSets()).find(item => item.id === setId)
          if (!set) throw new Error('Set unavailable')
          if (current()) groupActions.current.handleSelectSet(set)
        }
      }
      void load().catch(() => {
        if (!current()) return
        groupActions.current.syncConversationRoute(null)
        notifyError(uiLangRef.current === 'zh' ? '无法打开目标设备上的分组。' : 'Group unavailable on the selected device.')
      })
    }
    resolveProject()
    window.addEventListener('hashchange', resolveProject)
    return () => {
      generation++
      window.removeEventListener('hashchange', resolveProject)
    }
  }, [chatApi, readScope, view])

  const openDevices = useCallback((initialBot?: BotEndpoint, inbox?: boolean) => {
    closeMobileDrawer()
    setDevicesOpen({ initialBot, inbox })
  }, [closeMobileDrawer])
  const navigateDevice = useCallback((target: DeviceWorkbenchTarget) => {
    if (target.kind === 'conversation' && target.environmentId === view.environmentId) {
      closeMobileDrawer()
      setDevicesOpen(null)
      runAfterLeavingEditors(() => {
        if (popoutOwner.owns(target.id)) {
          markConversationRead(target.id)
          void chatApi.focusConversationPopout(target.id)
          occupyConversationInMain(target.id, currentConversationRef.current)
          return
        }
        markConversationRead(target.id)
        void handleSelectConversation(target.id)
      }, { restoreCurrentRoute: false })
      return
    }
    const hash = target.kind === 'schedule' ? scheduleHash(target.id)
      : target.kind === 'project' || target.kind === 'set' ? '#chat?' + target.kind + '=' + encodeURIComponent(target.id)
        : conversationHash(target.kind === 'bot' ? target.homeConversationId ?? null : target.id)
    runAfterLeavingEditors(() => {
      try {
        const registry = getSharedEnvironmentRegistry()
        if (registry.getSnapshot().states[target.environmentId]?.phase !== 'connected') throw new Error('Offline')
        closeMobileDrawer()
        pendingPanel.current = target.botPanel ? target : null
        navigationProbe.begin(target)
        openEnvironmentRoute(registry, target.environmentId, hash)
        setDevicesOpen(null)
      } catch {
        notifyError(uiLang === 'zh' ? '目标设备不可用，请重新连接。' : 'Reconnect the target device first.')
      }
    }, { restoreCurrentRoute: false })
  }, [
    chatApi, closeMobileDrawer, handleSelectConversation, markConversationRead, navigationProbe,
    occupyConversationInMain, pendingPanel, popoutOwner, runAfterLeavingEditors, uiLang, view.environmentId,
  ])

  const inbox = useContext(DeviceInboxContext)
  const viewedTopic = chatView === 'conversation' && !conversationOccupied && !devicesOpen && !resuming
    ? currentConversation?.id : undefined
  useEffect(() => inbox?.view({
    environmentId: view.environmentId, conversationId: viewedTopic, navigate: navigateDevice, zh: uiLang === 'zh',
  }), [inbox, view.environmentId, viewedTopic, navigateDevice, uiLang])

  const handleSidebarSelectProject = useCallback((project: ChatProject | null) => {
    const owner = project?.environment_id || project?.environmentId
    if (project && owner && owner !== environmentView().environmentId) {
      navigateDevice({ kind: 'project', environmentId: owner, id: project.id })
      return
    }
    closeMobileDrawer()
    runAfterLeavingEditors(() => handleSelectProject(project))
  }, [closeMobileDrawer, handleSelectProject, navigateDevice, runAfterLeavingEditors])

  const handleSidebarSelectSet = useCallback((set: ChatSet | null) => {
    if (set?.environmentId && set.environmentId !== view.environmentId) {
      navigateDevice({ kind: 'set', environmentId: set.environmentId, id: set.id })
      return
    }
    closeMobileDrawer()
    runAfterLeavingEditors(() => handleSelectSet(set))
  }, [closeMobileDrawer, handleSelectSet, navigateDevice, runAfterLeavingEditors, view.environmentId])

  const handleSidebarSelectConversation = useCallback((
    id: string,
    conversation?: ConversationListItem | ConversationSearchHit,
    scope?: ConversationSelectionScope,
  ) => {
    const owner = conversation?.environmentId ?? conversation?.environment_id
    if (owner && owner !== view.environmentId) {
      navigateDevice({ kind: 'conversation', environmentId: owner, id })
      return
    }
    const peerTarget = parsePeerDelegatedThreadId(id)
    if (peerTarget) {
      closeMobileDrawer()
      openPeerThreadViewer(peerTarget)
      return
    }
    closeMobileDrawer()
    const focusMessageId =
      conversation && 'match_message_id' in conversation
        ? conversation.match_message_id ?? conversation.matchMessageId ?? undefined
        : conversation && 'matchMessageId' in conversation
          ? conversation.matchMessageId ?? undefined
          : undefined
    const focusReasoning = Boolean(conversation && (
      ('match_field' in conversation && conversation.match_field === 'reasoning')
      || ('matchField' in conversation && conversation.matchField === 'reasoning')
    ))
    runAfterLeavingEditors(() => {
      // 跨项目/集点击必须是一次原子导航。这里仅更新导航上下文，不调用
      // handleSelectProject/handleSelectSet（两者会清空会话并写 #chat）。
      if (scope) {
        setSelectedProject(scope.project)
        setSelectedSet(scope.set)
      }
      if (popoutOwner.owns(id)) {
        markConversationRead(id)
        void chatApi.focusConversationPopout(id)
        occupyConversationInMain(id, conversation ?? currentConversationRef.current)
        return
      }
      if (conversation && !('match_message_id' in conversation) && !('matchMessageId' in conversation)) {
        const hint = headerHintFromListItem(conversation)
        if (hint && !localHeaderHintsRef.current.has(hint.id)) {
          localHeaderHintsRef.current.set(hint.id, hint)
        }
      }
      if (conversation?.triage?.unread) {
        warmConversationCache.forget(id)
      }
      markConversationRead(id)
      void handleSelectConversation(id, {
        focusMessageId: focusMessageId || undefined,
        focusReasoning,
      })
    }, { restoreCurrentRoute: false })
  }, [chatApi, closeMobileDrawer, handleSelectConversation, markConversationRead, occupyConversationInMain, popoutOwner, runAfterLeavingEditors, warmConversationCache, navigateDevice, view.environmentId])

  const handleTimelineOpenConversation = useCallback((id: string, focusMessageId?: string) => {
    const peerTarget = parsePeerDelegatedThreadId(id)
    if (peerTarget) {
      openPeerThreadViewer(peerTarget)
      return
    }
    if (!focusMessageId) {
      handleSidebarSelectConversation(id)
      return
    }
    runAfterLeavingEditors(() => {
      void handleSelectConversation(id, { focusMessageId })
    }, { restoreCurrentRoute: false })
  }, [handleSidebarSelectConversation, handleSelectConversation, runAfterLeavingEditors])

  const handleSidebarNewConversation = useCallback(() => {
    closeMobileDrawer()
    runAfterLeavingEditors(() => void handleNewConversation())
  }, [closeMobileDrawer, handleNewConversation, runAfterLeavingEditors])

  const handleSidebarConversationDeleted = useCallback(() => {
    forgetRememberedChatRoute()
    clearDisplayedConversation()
    // 对话库/中心页删当前会话时只清会话态，别写 #chat 把中心页冲掉
    const path = hashPath()
    if (getRouteConversationId() !== null || path === 'chat' || path === '') {
      syncConversationRoute(null)
    }
    // 不在这里 refreshSidebar。归档会在 persist 之前就清当前会话；提前 refetch
    // 会把尚未 archived 的条目写回侧栏，下面的行跟着上下抽一截。调用方在写盘
    // 之后自己 loadSidebarData / onConversationsChanged。
  }, [clearDisplayedConversation, syncConversationRoute])

  const handleSidebarForceDropConversation = useCallback((id: string) => {
    // B3：侧栏删除时强制清掉该会话的 in-flight/快照/乐观项，
    // 使乐观合并不再保留它（删"generating"会话也能立即从侧栏消失）。
    dropConversationLocally(id)
    clearRunMark(id)
  }, [clearRunMark, dropConversationLocally])

  // 侧栏真实列表 refetch 落地 → 剪掉不再生成中的乐观条目。乐观项的生命期是
  // 「发送 → settle（原地换成模型标题，SwapTitle 播打字机）→ 下一次 refetch 接管」：
  // settle 时不能立即剪（refetch 未落地、新会话在真实列表里还没有，剪了行就卸载一帧、
  // 重建后打字机不播）；refetch 落地后真实条目已就位（同 key 无缝接管），或该会话已被
  // 归档/删除（不该再并回）——两种情况都该剪。仍在 generating 的保留（长跑 run 期间
  // 任何无关刷新不得把乐观标题打回「新对话」）。
  const handleSidebarConversationsLoaded = useCallback((catalog?: SidebarConversations) => {
    if (catalog?.conversations) {
      for (const item of catalog.conversations) {
        const hint = headerHintFromListItem(item)
        if (!hint) continue
        const existing = localHeaderHintsRef.current.get(hint.id)
        if (!existing) {
          localHeaderHintsRef.current.set(hint.id, hint)
        } else {
          localHeaderHintsRef.current.set(hint.id, {
            ...existing,
            title: hint.title ?? existing.title,
            botId: hint.botId ?? existing.botId,
            projectId: hint.projectId ?? existing.projectId,
            worktreePath: hint.worktreePath ?? existing.worktreePath,
            agentRuntime: hint.agentRuntime ?? existing.agentRuntime,
            providerId: hint.providerId || existing.providerId,
            model: hint.model || existing.model,
          })
        }
      }
    }
    if (getScheduleRoute().view === 'workspaces') setWorkspaceRefreshKey(value => value + 1)
    if (catalog?.runningConversationIds) {
      const runningSet = new Set(catalog.runningConversationIds)
      const toSync = executionOwner.reconcileRunningConversations(runningSet)
      for (const id of toSync) {
        if (!popoutOwner.owns(id)) void chatApi.syncConversation(id).catch(() => {})
      }
      for (const waitingId of interactionInbox.getSnapshot().waitingConversations.keys()) {
        if (!runningSet.has(waitingId) && !executionOwner.snapshot(waitingId).inFlight) {
          interactionInbox.observe({ kind: 'drop', conversationId: waitingId })
        }
      }
    }
    if (catalog?.pendingInteractions) {
      interactionInbox.reconcileDirectoryWaiting(catalog.pendingInteractions)
    }
    syncGeneratingConversationIds()
    setOptimisticSidebarConversations((prev) =>
      pruneSettledOptimisticItems(prev, generatingConversationIdsRef.current))
  }, [chatApi, executionOwner, interactionInbox, popoutOwner, syncGeneratingConversationIds])

  const openSidebarConversationRef = useRef<ConversationListItem | null>(null)
  const openSidebarConversation = useMemo(() => {
    const next = currentConversation
      ? optimisticConversationListItem(
        currentConversation,
        conversationLastMessageContent(currentConversation),
      )
      : null
    if (sameSidebarConversationItem(openSidebarConversationRef.current, next)) {
      return openSidebarConversationRef.current
    }
    openSidebarConversationRef.current = next
    return next
  }, [currentConversation])

  const settingsPanelActive = chatView === 'settings'

  const handleSidebarOpenExtensionsItem = useCallback((item: ExtensionsNavItem) => {
    closeMobileDrawer()
    // 设置页开着时点扩展项：先走退场（会 flush 自动保存），否则设置页被硬切走、动画不播。
    // 侧栏在设置页下常驻可点（见下方 collapsed 注释）后这条路径才可达。
    runAfterLeavingEditors(() => openExtensionsItem(item))
  }, [closeMobileDrawer, openExtensionsItem, runAfterLeavingEditors])

  const handleSidebarOpenSettings = useCallback((tab?: 'about' | 'sessions') => {
    closeMobileDrawer()
    if (settingsPanelActive) {
      if (tab) {
        openEmbeddedSettings(tab)
        return
      }
      if (settingsRef.current) {
        void settingsRef.current.requestClose()
      } else {
        handleSettingsClose()
      }
      return
    }
    runAfterLeavingEditors(() => {
      openEmbeddedSettings(tab ?? 'chat')
    })
  }, [closeMobileDrawer, settingsPanelActive, handleSettingsClose, openEmbeddedSettings, runAfterLeavingEditors])

  // 侧栏账户菜单：语言切换 / 用量。都是全局行为，所以留在 Chat 这层，
  // 侧栏只负责触发（它拿不到 settings 也不该自己全量保存）。
  const handleSidebarSelectLang = useCallback((next: Lang) => {
    void (async () => {
      try {
        await updateSettingsCached((settings) => ({ ...settings, settingsLanguage: next }))
      } catch (err) {
        console.error('Failed to save UI language:', err)
      }
    })()
  }, [])

  const handleSidebarOpenUsage = useCallback(() => {
    closeMobileDrawer()
    if (settingsPanelActive) {
      openEmbeddedSettings('usage')
      return
    }
    runAfterLeavingEditors(() => {
      openEmbeddedSettings('usage')
    })
  }, [closeMobileDrawer, openEmbeddedSettings, runAfterLeavingEditors, settingsPanelActive])

  const handleSidebarSearchOpenChange = useCallback((open: boolean) => {
    if (open) {
      runAfterLeavingSettings(() => setSearchOpen(true))
      return
    }
    setSearchOpen(false)
  }, [runAfterLeavingSettings])

  const handleExpandSidebar = useCallback(() => {
    setSidebarCollapsedPersisted(false)
  }, [setSidebarCollapsedPersisted])
  const handleCenterNewConversation = useCallback(() => {
    void handleNewConversation()
  }, [handleNewConversation])
  const handleRefreshSkills = useCallback(() => {
    void loadSkills(false, true)
  }, [loadSkills])

  const handleOpenConversationPopout = useCallback(async (conversationId: string) => {
    try {
      const change = await popoutOwner.open(conversationId)
      setExclusiveConversationIds(change.next)
      await reconcilePopouts(change.previous, change.next)
    } catch (err) {
      const message = typeof err === 'string' ? err : (err as Error).message || i18n[uiLang].chatPopoutLimit
      setPopoutNotice(message)
    }
  }, [reconcilePopouts, popoutOwner, uiLang])

  const handleDockConversationPopout = useCallback(async (conversationId: string) => {
    try {
      const change = await popoutOwner.close(conversationId)
      setExclusiveConversationIds(change.next)
      await reconcilePopouts(change.previous, change.next)
    } catch (err) {
      setPopoutNotice(typeof err === 'string' ? err : (err as Error).message || '无法收回独立窗口')
    }
  }, [reconcilePopouts, popoutOwner])

  const [handoffConversationId, setHandoffConversationId] = useState<string | null>(null)
  const handleCloseDevices = useCallback(() => setDevicesOpen(null), [])
  const handleCloseHandoff = useCallback(() => setHandoffConversationId(null), [])
  const handlePeerThreadConnect = useCallback((envId: string, threadId: string) => {
    runAfterLeavingEditors(() => {
      openEnvironmentRoute(getSharedEnvironmentRegistry(), envId, conversationHash(threadId))
    }, { restoreCurrentRoute: false })
  }, [runAfterLeavingEditors])
  const handleReloadConversation = useCallback((id: string) => {
    void reloadConversation(id)
  }, [reloadConversation])
  const handleHandoffCompleted = useCallback(() => {
    if (handoffConversationId) {
      void reloadConversation(handoffConversationId)
    }
    refreshSidebar()
  }, [handoffConversationId, refreshSidebar, reloadConversation])

  const currentConversationInFlight = Boolean(
    currentConversation?.id && executionOwner.snapshot(currentConversation.id).inFlight,
  )
  const currentConversationCancellationRequested = Boolean(
    currentConversation?.id && executionOwner.isCancellationRequested(currentConversation.id),
  )
  const currentConversationBusy = Boolean(
    currentConversation?.id && (
      currentConversationInFlight
      || previewOwner.isStreaming(currentConversation.id)
      || compactingConversationIds.has(currentConversation.id)
    ),
  )

  const resolvePendingConversationHint = useCallback((targetId: string): PendingConversationHeaderHint | null => {
    const local = localHeaderHintsRef.current.get(targetId)
    if (local) return local
    if (readScope > 0) {
      const remembered = sessionConversationHeaderHints.get(headerHintCacheKey(readScope, view.environmentId, targetId))
      if (remembered) return remembered
    }
    return null
  }, [readScope, view.environmentId])

  // 会话页顶栏控件。非 mac 渲染进全宽标题栏带（单行 chrome），mac 仍留在主区 52px 顶栏。
  const conversationTitlebarControls = useMemo(() => (
    <ConversationTitlebarControls
      readOnly={resuming}
      activeAgentRuntime={activeAgentRuntime}
      externalAgent={activeExternalAgent}
      externalAgents={detectedExternalAgents}
      detectingAgent={agentScanStatus === 'loading'}
      draftProjectId={selectedProject?.id}
      conversation={currentConversation}
      conversationProjectId={currentConversation ? (currentConversation.project_id ?? currentConversation.projectId ?? null) : undefined}
      conversationWorktreePath={currentConversation?.worktree?.path ?? null}
      resolvePendingConversationHint={resolvePendingConversationHint}
      runtimeLocked={Boolean(currentConversation?.runtime_locked) || conversationOccupied}
      usesExternalRuntime={usesExternalRuntime}
      usesChatRuntime={usesChatRuntime}
      activeProviderId={activeProviderId}
      activeModel={activeModel}
      thinkingLevel={activeThinkingLevel}
      approvalPolicy={approvalPolicy}
      dockOpen={dockOpen}
      uiLang={uiLang}
      onRuntimeChange={handleRuntimeChange}
      onExternalModelChange={handleExternalModelChange}
      onModelChange={handleModelChange}
      onThinkingLevelChange={handleThinkingLevelChange}
      onApprovalPolicyChange={handleApprovalPolicyChange}
      onSandboxChange={handleExternalSandboxChange}
      busy={currentConversationBusy || streamCoarse.streaming || streamCoarse.cancelling}
      onOpenPopout={supportsPopouts ? handleOpenConversationPopout : undefined}
      onOpenHandoff={setHandoffConversationId}
      onToggleDock={handleToggleDock}
      workdir={repositories.selected || dock.workspaceWorkdir}
      workspaceReadOnly={dock.workspaceReadOnly}
      projectName={repositories.relative || selectedProject?.name || conversationProject?.name || null}
      onOpenGitPanel={handleOpenDockGit}
      onOpenTasks={handleOpenDockTasks}
      onOpenConversation={handleSidebarSelectConversation}
      historyBranches={currentConversation && !usesExternalRuntime ? {
        revision: currentConversation.revision,
        disabled: currentConversationBusy || streamCoarse.streaming || streamCoarse.cancelling || conversationOccupied,
        onSwitch: handleSwitchBranch,
      } : null}
      environment={(() => {
        const worktree = currentConversation?.worktree ?? null
        const started = Boolean(currentConversation && !currentConversationIsBlank)
        return {
          worktree: worktree ? true : draftWorktree,
          worktreeBranch: worktree?.branch ?? null,
          // 已有 worktree 或已开始的对话不能再切换；绑定原目录的外部会话由后端拒绝。
          locked: Boolean(worktree) || started,
          onChange: composerDraftSetters.setWorktree,
        }
      })()}
      usage={{
        conversation: currentConversation,
        draftProjectId: selectedProject?.id,
        providerId: activeProviderId,
        externalAgentId: usesExternalRuntime ? activeAgentRuntime.externalAgentId ?? null : null,
        externalAccount: activeExternalAgent?.capabilities.account === 'native',
      }}
      contextState={contextState}
    />
  ), [
    activeAgentRuntime,
    activeExternalAgent,
    detectedExternalAgents,
    agentScanStatus,
    activeModel,
    activeProviderId,
    activeThinkingLevel,
    approvalPolicy,
    currentConversation,
    resolvePendingConversationHint,
    dockOpen,
    handleApprovalPolicyChange,
    handleExternalSandboxChange,
    handleExternalModelChange,
    handleModelChange,
    handleOpenConversationPopout,
    supportsPopouts,
    handleRuntimeChange,
    handleThinkingLevelChange,
    handleToggleDock,
    repositories.selected,
    repositories.relative,
    dock.workspaceWorkdir,
    dock.workspaceReadOnly,
    handleOpenDockGit,
    handleOpenDockTasks,
    handleSidebarSelectConversation,
    handleSwitchBranch,
    currentConversationBusy,
    conversationOccupied,
    conversationProject?.name,
    currentConversationIsBlank,
    draftWorktree,
    composerDraftSetters,
    contextState,
    resuming,
    selectedProject?.id,
    selectedProject?.name,
    streamCoarse.streaming,
    streamCoarse.cancelling,
    uiLang,
    usesChatRuntime,
    usesExternalRuntime,
  ])

  const handleTitlebarToggleSidebar = useCallback(() => {
    if (sidebarCollapsed) setSidebarCollapsedPersisted(false)
    else handleCollapseSidebar()
  }, [handleCollapseSidebar, setSidebarCollapsedPersisted, sidebarCollapsed])
  const handleTitlebarNewConversation = useCallback(() => {
    closeMobileDrawer()
    runAfterLeavingEditors(() => void handleNewConversation())
  }, [closeMobileDrawer, handleNewConversation, runAfterLeavingEditors])
  const handleDismissHookWarning = useCallback(() => setHookWarning(null), [])
  const handleCloseImageViewer = useCallback(() => setImageViewer(null), [])

  const inputBarProps = useMemo<InputBarProps>(() => resuming ? {
    conversationId: currentConversation?.id, usesExternalRuntime, autoFocus: true,
    onSend: () => false, disabled: true, draftOnly: true,
  } : ({
    onSend: handleSendMessage,
    onSendWhileRunning: savingSelection ? undefined : handleSendWhileRunning,
    runningSubmitMode,
    canSteerWhileRunning: canSteerCurrentConversation,
    disabled: savingSelection || currentConversationBusy,
    onCancel: handleCancelStream,
    cancelVisible: streamCoarse.streaming || (currentConversationInFlight && !currentConversationCancellationRequested),
    cancelling: streamCoarse.cancelling,
    onOpenSettings: handleOpenChatSettings,
    onOpenTools: openSkillCenter,
    onNewChat: handleNewConversation,
    onReloadSkills: handleReloadSkills,
    onCompactContext: handleCompressContext,
    onClearChat: handleClearChat,
    enabledTools,
    toolsDisabledReason,
    toolStatusHint,
    sendDisabledReason,
    agentPlanState: currentConversation?.agent_plan_state ?? currentConversation?.agentPlanState ?? null,
    agentTodoState: currentConversation?.agent_todo_state ?? currentConversation?.agentTodoState ?? null,
    onAgentPlanModeChange: handleAgentPlanModeChange,
    usesChatRuntime,
    enabledSkills: usesChatRuntime ? [] : slashSkills,
    onOpenSkillSettings: openSkillCenter,
    projectId: selectedProject?.id ?? conversationProject?.id ?? null,
    workspacePicker: currentConversation ? undefined : {
      project: selectedProject,
      repositories,
      worktree: draftWorktree,
      onWorktreeChange: composerDraftSetters.setWorktree,
      onSelectProject: handleSidebarSelectProject,
      onCreateProject: () => createProjectRef.current?.(),
    },
    selectedSet,
    onSelectSet: handleSidebarSelectSet,
    currentAssistant: activeBotId ? null : composerCurrentAssistant,
    onOpenAssistantCenter: activeBotId ? undefined : openAssistantCenter,
    onSelectAssistant: activeBotId ? undefined : handleSelectAssistant,
    autoFocus: true,
    usesExternalRuntime,
    externalAgentName: activeAgentRuntime.externalAgentId ?? null,
    conversationId: currentConversation?.id ?? null,
    botId: activeBotId,
    inputHistory: currentConversation?.messages
      .filter((message) => message.role === 'user' && !isBotSyntheticUserMessage(message.content)
        && !botDirectMessageRef(message.botDirectMessage ?? message.bot_direct_message))
      .map((message) => message.content),
    onLoadInputHistory: isPartialConversation(currentConversation) ? loadInputHistory : undefined,
    knowledgeBaseIds: composerKnowledgeBaseIds,
    onChangeKnowledgeBaseIds: handleChangeKnowledgeBaseIds,
    forceKnowledgeSearch: composerForceKnowledgeSearch,
    onToggleForceKnowledgeSearch: handleToggleForceKnowledgeSearch,
    additionalDirectories: composerAdditionalDirectories,
    onChangeAdditionalDirectories: handleChangeAdditionalDirectories,
    additionalDirectoryPrimaryRoot: selectedProject?.root_path ?? selectedProject?.rootPath ?? null,
    mcpServers,
    onToggleMcpServer: handleToggleMcpServer,
    webSearchMode: activeWebSearchMode,
    onSetWebSearchMode: handleSetWebSearchMode,
    builtinWebSearchSupported: activeBuiltinWebSearchSupported,
    replyModels: activeBotId ? [] : activeReplyModels,
    onChangeReplyModels: activeBotId ? undefined : handleChangeReplyModels,
    contextSlot: composerContextSlot,
    modeOptions: composerModes.options,
    modeValue: composerModes.current,
    onModeChange: handleComposerModeChange,
    presetOptions: composerPresets.options,
    presetValue: composerPresets.current,
    onPresetChange: handleExternalPresetChange,
    presetLocked: Boolean(currentConversation) && !currentConversationIsBlank,
    presetLockedReason: i18n[uiLang].chatAgentPresetLocked,
  }), [
    resuming,
    activeBotId,
    activeAgentRuntime.externalAgentId,
    activeBuiltinWebSearchSupported,
    activeReplyModels,
    activeWebSearchMode,
    composerModes,
    composerDraftSetters,
    draftWorktree,
    repositories,
    handleSidebarSelectProject,
    composerPresets,
    composerContextSlot,
    composerCurrentAssistant,
    composerForceKnowledgeSearch,
    composerKnowledgeBaseIds,
    composerAdditionalDirectories,
    loadInputHistory,
    conversationProject,
    currentConversation,
    currentConversationIsBlank,
    enabledTools,
    handleAgentPlanModeChange,
    handleReloadSkills,
    handleCancelStream,
    handleChangeKnowledgeBaseIds,
    handleChangeAdditionalDirectories,
    handleChangeReplyModels,
    handleClearChat,
    handleCompressContext,
    handleComposerModeChange,
    handleExternalPresetChange,
    handleOpenChatSettings,
    handleSendWhileRunning,
    runningSubmitMode,
    canSteerCurrentConversation,
    handleSelectAssistant,
    handleSendMessage,
    handleSetWebSearchMode,
    handleSidebarSelectSet,
    handleToggleForceKnowledgeSearch,
    handleToggleMcpServer,
    handleNewConversation,
    currentConversationBusy,
    currentConversationInFlight,
    currentConversationCancellationRequested,
    savingSelection,
    mcpServers,
    openAssistantCenter,
    openSkillCenter,
    selectedProject,
    selectedSet,
    slashSkills,
    streamCoarse,
    toolsDisabledReason,
    toolStatusHint,
    sendDisabledReason,
    uiLang,
    usesChatRuntime,
    usesExternalRuntime,
  ])

  const messageListProps = useMemo<MessageListProps>(() => {
    const conversation = currentConversation
    const history = {
      conversationId: conversation?.id,
      botId: activeBotId,
      externalAgentId: usesExternalRuntime ? activeAgentRuntime.externalAgentId ?? undefined : undefined,
      messages: displayMessages,
      agentHandoffs: conversation?.agent_handoffs,
      externalHistory: conversation?.external_history,
      forkOrigin: conversation?.forked_from ?? conversation?.forkedFrom,
      onOpenConversation: handleTimelineOpenConversation,
      historyGap: conversation?.history_gap,
      historyStart: conversation?.history_start ?? 0,
      historyTurnCount: conversation?.history_turn_count,
      historyRevision: conversation?.revision,
      historyDirectory: conversation?.history_directory ?? EMPTY_HISTORY_DIRECTORY,
      historyArtifacts: conversation?.history_artifacts,
      agentPlanState: conversation?.agent_plan_state ?? conversation?.agentPlanState,
      sessionProviderId: conversation?.provider_id,
      sessionModel: conversation?.model,
      groupSelections: conversation?.group_selections ?? conversation?.groupSelections,
      lang: uiLang,
    }
    if (resuming) return {
      ...history, contextState, renderRequestId: conversationRenderRequestId, onInitialRender: handleConversationFirstCommit,
    }
    return {
      ...history,
      contextState,
      historyLoadError: historyLoadError?.conversationId === currentConversation?.id
        ? historyLoadError?.message : null,
      onLoadHistory: navigation.loadHistoryPage,
      onFocusHistoryMessage: navigation.focusHistoryMessage,
      renderRequestId: conversationRenderRequestId,
      onInitialRender: handleConversationFirstCommit,
      assistantStreamStatsByMessageId,
      onUpdateMessage: handleUpdateMessage,
      onRegenerateMessage: handleRegenerateMessage,
      onReplyWithModel: (
        usesExternalRuntime || activeAgentPlanMode !== 'act' || Boolean(activeBotId)
          ? undefined
          : handleReplyWithModel
      ),
      onForkMessage: handleForkMessage,
      forkWorktreeWorkdir: (
        conversationProject
        && !activeBotId
        && !(currentConversation?.set_id ?? currentConversation?.setId)
          ? (currentConversation?.worktree?.path || repositories.selected || dockWorkdir || '')
          : ''
      ),
      forkWorktreeRepository: (
        conversationProject
        && !activeBotId
        && !(currentConversation?.set_id ?? currentConversation?.setId)
        && !currentConversation?.worktree
          ? (repositories.relative || null)
          : null
      ),
      onRewindMessage: handleRewindMessage,
      onDeleteMessage: handleDeleteMessage,
      messageDeleteLabel: usesExternalRuntime ? i18n[uiLang].dialogDelete : i18n[uiLang].chatMessageRemoveFromBranch,
      onSaveMessageToNote: handleSaveMessageToNote,
      onExecuteAgentPlan: handleExecuteAgentPlan,
      onSendPrompt: handleSendInteractivePrompt,
      onSetGroupSelection: handleSetGroupSelection,
      compactionInProgress: contextCompressing,
      animateClearBoundaryId: animateClearBoundaryId,
      focusMessageId: messageFocus?.messageId,
      focusReasoning: messageFocus?.reasoning,
      onFocusMessageHandled: () => setMessageFocus(null),
    }
  }, [
    resuming,
    animateClearBoundaryId,
    assistantStreamStatsByMessageId,
    contextCompressing,
    contextState,
    currentConversation,
    historyLoadError,
    conversationRenderRequestId,
    displayMessages,
    navigation.focusHistoryMessage,
    navigation.loadHistoryPage,
    handleConversationFirstCommit,
    handleTimelineOpenConversation,
    handleDeleteMessage,
    handleExecuteAgentPlan,
    handleSendInteractivePrompt,
    handleForkMessage,
    handleRegenerateMessage,
    handleReplyWithModel,
    handleRewindMessage,
    handleSaveMessageToNote,
    handleSetGroupSelection,
    handleUpdateMessage,
    uiLang,
    messageFocus,
    usesExternalRuntime,
    activeAgentRuntime.externalAgentId,
    activeAgentPlanMode,
    activeBotId,
    conversationProject,
    dockWorkdir,
    repositories.selected,
    repositories.relative,
  ])

  const cancellingInteractions = currentConversation ? executionOwner.isCancellationRequested(currentConversation.id) : false
  const pendingSlot = useMemo(() => cancellingInteractions ? null : (
    <PendingInteractionSlot
      snapshot={interactionSnapshot}
      activeAgentRuntime={activeAgentRuntime}
      onResolveToolConfirm={resolvePendingToolConfirm}
      onResolveSessionConsent={resolvePendingSessionConsent}
      onDismissUserPrompt={dismissPendingUserPrompt}
      onPersistApprovedSandbox={persistApprovedExternalSandbox}
    />
  ), [
    activeAgentRuntime, cancellingInteractions, dismissPendingUserPrompt, interactionSnapshot, persistApprovedExternalSandbox,
    resolvePendingSessionConsent, resolvePendingToolConfirm,
  ])

  const showConversationDock = chatView === 'conversation' && !conversationOccupied
    && (!usesChatRuntime || Boolean(dock.subagent.selection) || (dockOpen && (dock.preview?.kind === 'file' || dock.tab === 'side_ask')))
  // 切往设置页或中心页时保留已挂载的 RightDock（折叠态不渲染工具栏、暂停轮询，且不强杀正在运行的 PTY 终端）。
  const [dockMounted, setDockMounted] = useState(showConversationDock)
  if (showConversationDock && !dockMounted) setDockMounted(true)
  const mobileDrawerVisible = useMobileSidebarDrawer({
    isMobileViewport,
    sidebarCollapsed,
    drawerDisabled: settingsPanelActive || chatView === 'onboarding',
    swipeDisabled: (showConversationDock && dockOpen) || Boolean(activeImageViewerItem),
    onOpen: handleExpandSidebar,
    onClose: closeMobileDrawer,
  })
  // 侧栏 / 右侧面板开合时，主区内容平移到新位置（只动 transform，不逐帧重排）。
  // 手机端侧栏和右侧 Dock 都是覆盖抽屉，不需要平移底层主区。
  usePanelShiftMotion(
    panelRow,
    isMobileViewport
      ? '00'
      : `${sidebarCollapsed || settingsPanelActive ? 0 : 1}${showConversationDock && dockOpen ? 1 : 0}`,
    chatView,
  )
  return (
    <LangContext.Provider value={uiLang}>
    <ChatSidebarBinding
      setPanels={setPanels}
      drawerOpen={mobileDrawerVisible}
      hidden={chatView === 'onboarding'}
      showTab={dock.showTab}
      onRender={onChatPerfProfiler}
      lang={uiLang}
      ownerEnvironmentId={view.environmentId}
      currentConversationId={currentConversation?.id}
      generatingConversationIds={generatingConversationIds}
      waitingConversations={interactionSnapshot.waitingConversations}
      conversationRunMarks={conversationRunMarks}
      optimisticConversations={optimisticSidebarConversations}
      openConversation={openSidebarConversation}
      createProjectRef={createProjectRef}
      selectedProject={selectedProject}
      onSelectProject={handleSidebarSelectProject}
      selectedSet={selectedSet}
      onSelectSet={handleSidebarSelectSet}
      onSelectConversation={handleSidebarSelectConversation}
      onOpenDevices={view.environmentId ? openDevices : undefined}
      onNavigateDevice={view.environmentId ? navigateDevice : undefined}
      onNewConversation={handleSidebarNewConversation}
      onOpenInPopout={supportsPopouts ? handleOpenConversationPopout : undefined}
      onConversationDeleted={handleSidebarConversationDeleted}
      onForceDropConversation={handleSidebarForceDropConversation}
      onConversationsLoaded={handleSidebarConversationsLoaded}
      onOpenExtensionsItem={handleSidebarOpenExtensionsItem}
      onOpenSettings={handleSidebarOpenSettings}
      onSelectLang={handleSidebarSelectLang}
      onOpenUsage={handleSidebarOpenUsage}
      settingsActive={settingsPanelActive}
      extensionsActive={extensionsActive}
      collapsed={sidebarCollapsed || settingsPanelActive}
      onToggleCollapsed={handleCollapseSidebar}
      width={sidebarWidth}
      onWidthChange={handleSidebarWidthChange}
      refreshKey={sidebarRefreshKey}
      profileRefreshKey={sidebarProfileRefreshKey}
      searchOpen={searchOpen}
      onSearchOpenChange={handleSidebarSearchOpenChange}
    />
    <AsyncQuestionsContext.Provider value={asyncQuestionsValue}>
    <Profiler id="ChatShell" onRender={onChatPerfProfiler}>
    <ChatDockTabContext.Provider value={dock.showTab}>
    <BotDirectHistoryProvider botId={chatView === 'conversation' ? activeBotId : null} conversationId={currentConversation?.id ?? null}
      onOpen={dockOpen ? dock.close : undefined} onOpenTopic={handleTimelineOpenConversation}>
      {titlebar && chatView !== 'onboarding' && createPortal(
        <ChatTitlebar
          sidebarExpanded={!sidebarCollapsed}
          /* 与下方 <Sidebar collapsed> 取反同源：设置页里侧栏也是收起的，
             只看 sidebarCollapsed 会在设置页多留一侧栏宽的空档。 */
          sidebarVisible={!(sidebarCollapsed || settingsPanelActive)}
          settingsMode={settingsPanelActive}
          onToggleSidebar={handleTitlebarToggleSidebar}
          onNewConversation={handleTitlebarNewConversation}
          dockVisible={showConversationDock && dockOpen}
          dockWidth={dock.width}
          dockToolbarRef={setDockToolbarHost}
          onToggleDock={showConversationDock ? handleToggleDock : undefined}
        >
          {chatView === 'conversation'
            ? (activeImageViewerItem
              ? <div ref={setImageViewerToolbarHost} className="flex min-w-0 flex-1 items-center gap-2 pr-2" data-tauri-drag-region />
              : <BotDirectHistoryTitlebar>{conversationTitlebarControls}</BotDirectHistoryTitlebar>)
            : chatView === 'automations'
              ? <div ref={setAutomationToolbarHost} className="flex min-w-0 flex-1 items-center pr-2" data-tauri-drag-region />
              : null}
        </ChatTitlebar>, titlebar,
      )}
        {mobileDrawerVisible && (
          <div
            className="chat-mobile-drawer-backdrop"
            onClick={closeMobileDrawer}
            aria-hidden="true"
          />
        )}

        <ChatRouteKeepAlive
          activeKey={chatView === 'conversation' || chatView === 'settings' ? chatView : 'center'}
          releaseSettings={releaseSettings}
        >
        {chatView !== 'conversation' ? (
          <ChatCenterViewport
            chatView={chatView}
            sidebarCollapsed={sidebarCollapsed}
            onExpandSidebar={handleExpandSidebar}
            onNewConversation={handleCenterNewConversation}
            onOnboardingExit={handleOnboardingExit}
            onSettingsChange={handleSettingsChange}
            settingsRef={settingsRef}
            settingsTab={settingsRoute.tab}
            onSelectPluginSection={openPluginSection}
            onOpenEmbeddedSettings={openEmbeddedSettings}
            onSettingsClose={handleSettingsClose}
            onContentReady={emitContentReady}
            currentConversationId={currentConversation?.id}
            generatingConversationIds={generatingConversationIds}
            onSelectConversation={handleSidebarSelectConversation}
            onConversationDeleted={handleSidebarConversationDeleted}
            onForceDropConversation={handleSidebarForceDropConversation}
            onRefreshSidebar={refreshSidebar}
            onSkillsChanged={handleRefreshSkills}
            onMarketUse={handleMarketUse}
            dockWorkdir={dockWorkdir}
            lang={uiLang}
            onOpenSettings={handleSidebarOpenSettings}
            onSelectLang={handleSidebarSelectLang}
            onOpenUsage={handleSidebarOpenUsage}
            onOpenReleaseHighlights={updateExperience.openReleaseHighlightsFromAbout}
            resolveReleaseHighlightsLabel={updateExperience.resolveReleaseHighlightsLabel}
            onRender={onChatPerfProfiler}
            availableSkills={availableSkills}
            currentAssistantId={currentAssistantId}
            hasCurrentConversation={Boolean(currentConversation)}
            onStartAssistantChat={handleStartAssistantChat}
            onStartBuilderChat={handleStartBuilderChat}
            onApplyAssistant={handleApplyAssistant}
            onOpenChatSettings={handleOpenChatSettings}
            onNewProjectChat={handleSidebarSelectProject}
            workspaceRefreshKey={workspaceRefreshKey}
            waitingConversations={interactionSnapshot.waitingConversations}
            registerTasksLeaveGuard={registerTasksLeaveGuard}
            onCreateTaskByChat={handleCreateTaskByChat}
            automationToolbarHost={automationToolbarHost}
          />
        ) : conversationOccupied ? (
          <PopoutOccupiedPlaceholder
            lang={uiLang}
            onFocus={() => {
              if (currentConversation?.id) void chatApi.focusConversationPopout(currentConversation.id)
            }}
            onDock={() => {
              if (currentConversation?.id) void handleDockConversationPopout(currentConversation.id)
            }}
            sidebarCollapsed={sidebarCollapsed}
            titlebarControls={conversationTitlebarControls}
            onToggleSidebar={handleTitlebarToggleSidebar}
            onNewConversation={handleTitlebarNewConversation}
          />
        ) : (
          <ChatConversationPane
            titlebarControls={conversationTitlebarControls}
            usesNativeTitlebar={usesNativeTitlebar}
            sidebarCollapsed={sidebarCollapsed}
            titlebarRowClass={chatTitlebarRowClass}
            titlebarMacInsetClass={chatTitlebarMacInsetClass}
            onToggleSidebar={handleTitlebarToggleSidebar}
            onNewConversation={handleTitlebarNewConversation}
            protocolVersionMismatch={protocolVersionMismatch}
            showEmptyHero={showEmptyHero}
            externalAgentId={usesExternalRuntime ? activeAgentRuntime.externalAgentId : null}
            currentAssistantName={currentAssistantSnapshot?.name ?? null}
            selectedProjectName={selectedProject?.name ?? null}
            selectedSetName={selectedSet?.name ?? null}
            inputBarProps={inputBarProps}
            messageListProps={messageListProps}
            hookWarning={hookWarning}
            currentConversationId={currentConversation?.id ?? null}
            currentConversation={currentConversation}
            onRetryConversation={navigation.retryConversation}
            onReloadConversation={handleReloadConversation}
            onDismissHookWarning={handleDismissHookWarning}
            importedHistoryStale={importedHistoryStale}
            pendingSlot={resuming ? null : pendingSlot}
            goalSlot={!resuming && visibleGoal ? (
              <GoalCard
                goal={visibleGoal}
                onEdit={handleEditGoal}
                onPause={handlePauseGoal}
                onResume={handleResumeGoal}
                onCancel={handleCancelGoal}
              />
            ) : null}
            queuedMessages={resuming ? NO_QUEUED_MESSAGES : currentQueuedMessages}
            canInsertQueuedMessage={canSteerCurrentConversation || !currentConversation || !generatingConversationIds.has(currentConversation.id)}
            onInsertQueuedMessage={handleInsertQueuedMessage}
            onRemoveQueuedMessage={handleRemoveQueuedMessage}
            onRestoreQueuedMessage={handleRestoreQueuedMessage}
            lang={uiLang}
            imageViewerItem={activeImageViewerItem}
            imageViewerToolbarInTitlebar={!usesNativeTitlebar}
            imageViewerToolbarHost={usesNativeTitlebar ? null : imageViewerToolbarHost}
            onCloseImageViewer={handleCloseImageViewer}
            onRender={onChatPerfProfiler}
          />
        )}
        </ChatRouteKeepAlive>
        {dockMounted && (
          <div className="contents">
            <RightDock
              key={readScope}
              open={showConversationDock && dockOpen}
              toolbarInTitlebar={!usesNativeTitlebar}
              toolbarHost={usesNativeTitlebar ? null : dockToolbarHost}
              width={dock.width}
              activeTab={dock.tab}
              openTabRequest={dock.openTabRequest}
              workdir={dockWorkdir}
              directoryStatus={dock.directoryStatus}
              retryDirectory={dock.retryDirectory}
              projectId={dockProjectId}
              repositories={repositories}
              lang={uiLang}
              botId={activeBotId}
              onBotUpdated={() => {
                refreshSidebar()
                if (currentConversationIdRef.current) {
                  void reloadConversation(currentConversationIdRef.current)
                }
              }}
              onBotDeleted={() => {
                handleSidebarConversationDeleted()
                refreshSidebar()
              }}
              conversationId={currentConversation?.id ?? null}
              conversationMessages={currentConversation?.messages}
              externalAgentId={usesExternalRuntime ? activeAgentRuntime.externalAgentId ?? undefined : undefined}
              treeExpanded={dock.treeExpanded}
              revealRequest={dock.reveal}
              previewRequest={dock.preview}
              sideAskRequest={dock.sideAsk}
              onSideAskRequestHandled={dock.onSideAskRequestHandled}
              sideAskProviderId={activeProviderId}
              sideAskModel={activeModel}
              sideAskThinkingLevel={activeThinkingLevel}
              conversationTitle={currentConversation?.title}
              subagent={dock.subagent.selection}
              onBackFromSubagent={dock.subagent.close}
              onOpenConversation={handleSidebarSelectConversation}
              onSendPrompt={handleSendInteractivePrompt}
              chatOnly={usesChatRuntime}
              onShownTabChange={dock.onShownTabChange}
              onToggleTab={dock.setTab}
              onOpenTabRequestHandled={dock.onOpenTabRequestHandled}
              onWidthChange={dock.setWidth}
              onClose={dock.close}
              onTreeExpandedChange={dock.setTreeExpanded}
              onInsertMention={dock.insertMention}
              onRevealInTree={dock.revealInTree}
            />
          </div>
        )}
    </BotDirectHistoryProvider>
    </ChatDockTabContext.Provider>
    </Profiler>
    </AsyncQuestionsContext.Provider>
    <ChatGlobalOverlays
      lang={uiLang}
      popoutNotice={popoutNotice}
      updateCardSuppressed={chatView === 'onboarding' || Boolean(updateExperience.activeHighlight)}
      activeHighlight={updateExperience.activeHighlight}
      onCloseHighlight={updateExperience.closeHighlightModal}
      onHighlightAction={updateExperience.handleHighlightAction}
      devicesOpen={devicesOpen}
      onCloseDevices={handleCloseDevices}
      onNavigateDevice={navigateDevice}
      onPeerThreadConnect={handlePeerThreadConnect}
      handoffConversationId={handoffConversationId}
      handoffConversationTitle={handoffConversationId ? currentConversation?.title : undefined}
      onCloseHandoff={handleCloseHandoff}
      onHandoffCompleted={handleHandoffCompleted}
    />
    </LangContext.Provider>
  )
})
