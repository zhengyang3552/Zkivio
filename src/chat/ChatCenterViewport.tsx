import { lazy, memo, Suspense, type ProfilerOnRenderCallback, type Ref } from 'react'
import type { MarketPlugin } from '../api/market'
import type { Lang } from '../components/i18n'
import type { SettingsShellHandle, SettingsTab } from '../settings/public/shell'
import { ChatSettingsPane } from './ChatSettingsPane'
import { ChatTitlebarActions } from './ChatTitlebarActions'
import type { ConversationSelectionScope } from './Sidebar'
import { WindowControls } from './WindowControls'
import { PluginCenterHeading, type PluginSection } from './market/PluginCenterHeading'
import {
  chatTitlebarMacInsetClass,
  chatTitlebarRowClass,
  usesNativeTitlebar,
} from './platform'
import type { ChatView } from './routeCodec'
import type { RunInteractionSnapshot } from './runInteractionInbox'
import type { RegisterTaskLeaveGuard } from './scheduledTasks/ScheduledTaskEditor'
import type {
  ChatAssistant,
  ChatProject,
  ConversationListItem,
  ConversationSearchHit,
  SkillMeta,
} from './types'

const OnboardingShell = lazy(() => import('../onboarding/public/shell').then((module) => ({
  default: module.OnboardingShell,
})))

const MediaStation = lazy(() => import('./media/MediaStation').then((module) => ({
  default: module.MediaStation,
})))

const KnowledgeCenter = lazy(() => import('./knowledge/KnowledgeCenter').then((module) => ({
  default: module.KnowledgeCenter,
})))

const NotesCenter = lazy(() => import('./notes/NotesCenter').then((module) => ({
  default: module.NotesCenter,
})))

const TasksCenter = lazy(() => import('./scheduledTasks/TasksCenter').then((module) => ({
  default: module.TasksCenter,
})))

const MarketPage = lazy(() => import('./market/MarketPage').then((module) => ({
  default: module.MarketPage,
})))

const SkillCenter = lazy(() => import('./centers/SkillCenter').then((module) => ({
  default: module.SkillCenter,
})))

const McpCenter = lazy(() => import('./centers/McpCenter').then((module) => ({
  default: module.McpCenter,
})))

const BotGroupRoomView = lazy(() => import('./bots/group/BotGroupRoomView').then((module) => ({
  default: module.BotGroupRoomView,
})))

export interface ChatCenterViewportProps {
  chatView: Exclude<ChatView, 'conversation'>
  sidebarCollapsed: boolean
  onExpandSidebar: () => void
  onNewConversation: () => void
  // Onboarding
  onOnboardingExit: () => void
  onSettingsChange: () => void
  // Settings
  settingsRef: Ref<SettingsShellHandle>
  settingsTab: SettingsTab
  onSelectPluginSection: (section: PluginSection) => void
  onOpenEmbeddedSettings: (tab?: SettingsTab) => void
  onSettingsClose: () => void
  onContentReady: () => void
  currentConversationId?: string
  generatingConversationIds: ReadonlySet<string>
  onSelectConversation: (
    id: string,
    conversation?: ConversationListItem | ConversationSearchHit,
    scope?: ConversationSelectionScope,
  ) => void
  onConversationDeleted: () => void
  onForceDropConversation: (id: string) => void
  onRefreshSidebar: () => void
  onSkillsChanged: () => void
  onMarketUse: (plugin: MarketPlugin) => Promise<void>
  dockWorkdir: string
  lang: Lang
  onOpenSettings: (tab?: 'about' | 'sessions') => void
  onSelectLang: (lang: Lang) => void
  onOpenUsage: () => void
  onOpenReleaseHighlights: (appVersion: string) => void
  resolveReleaseHighlightsLabel: (appVersion: string, lang: Lang) => string | undefined
  onRender: ProfilerOnRenderCallback
  // Assistants
  availableSkills: SkillMeta[]
  currentAssistantId: string | null
  hasCurrentConversation: boolean
  onStartAssistantChat: (assistant: ChatAssistant) => unknown
  onStartBuilderChat: () => unknown
  onApplyAssistant: (assistantId: string | null) => unknown
  // Media
  onOpenChatSettings: () => void
  // Tasks (Schedules / Automations)
  onNewProjectChat: (project: ChatProject) => void
  workspaceRefreshKey: number
  waitingConversations: RunInteractionSnapshot['waitingConversations']
  registerTasksLeaveGuard: RegisterTaskLeaveGuard
  onCreateTaskByChat: (prompt: string) => void
  automationToolbarHost: HTMLDivElement | null
}

/**
 * 所有非会话路由视图（引导、设置、助手、知识库、媒体、笔记、任务中心）的组合视口。
 * 用 memo 隔离会话流式与输入态更新，避免无关状态变化拖累中心页重渲。
 */
export const ChatCenterViewport = memo(function ChatCenterViewport({
  chatView,
  sidebarCollapsed,
  onExpandSidebar,
  onNewConversation,
  onOnboardingExit,
  onSettingsChange,
  settingsRef,
  settingsTab,
  onSelectPluginSection,
  onOpenEmbeddedSettings,
  onSettingsClose,
  onContentReady,
  currentConversationId,
  generatingConversationIds,
  onSelectConversation,
  onConversationDeleted,
  onForceDropConversation,
  onRefreshSidebar,
  onSkillsChanged,
  onMarketUse,
  dockWorkdir,
  lang,
  onOpenSettings,
  onSelectLang,
  onOpenUsage,
  onOpenReleaseHighlights,
  resolveReleaseHighlightsLabel,
  onRender,
  availableSkills,
  currentAssistantId,
  hasCurrentConversation,
  onStartAssistantChat,
  onStartBuilderChat,
  onApplyAssistant,
  onOpenChatSettings,
  onNewProjectChat,
  workspaceRefreshKey,
  waitingConversations,
  registerTasksLeaveGuard,
  onCreateTaskByChat,
  automationToolbarHost,
}: ChatCenterViewportProps) {
  // 中心页（专家/技能/MCP）去掉了整行「返回聊天」顶栏后，窗口顶部不再可拖拽；
  // 且侧栏收起时页面上没有任何展开侧栏/离开中心页的入口（会被困住）。
  // 用一条浮在内容 padding 区上的细拖拽带兜底：始终可拖动窗口，
  // 侧栏收起时在带内浮出「展开侧栏 + 新建聊天」，与会话页收起态的顶栏行为一致。
  // 带高 24px（低于各中心页 pt-7/py-6 的内容起点），不遮挡任何可交互内容；
  // 收起态按钮行复用会话页收起态顶栏的同一套行高/缩进类（52px 行 + mac 交通灯缩进），
  // 保证收起/展开、中心页/会话页之间按钮位置完全不跳。
  //
  // 仅 macOS 需要：Windows / Linux 的 ChatTitlebar 是一条常驻全宽带，
  // 拖拽区与那两枚按钮本就在带里且不随侧栏收展移动，这条兜底带纯属重复。
  const centerPageTopStrip = usesNativeTitlebar ? (
    <div className="absolute inset-x-0 top-0 z-20 h-6" data-tauri-drag-region>
      {sidebarCollapsed && (
        <div
          className={`chat-titlebar-row ${chatTitlebarRowClass} ${chatTitlebarMacInsetClass} chat-titlebar-row--collapsed-mac`}
          data-tauri-drag-region
        >
          <ChatTitlebarActions
            sidebarExpanded={false}
            onToggleSidebar={onExpandSidebar}
            onNewConversation={onNewConversation}
          />
        </div>
      )}
    </div>
  ) : null

  // 中心页为上方那条收起态按钮行让出的高度（Windows / Linux 无此行，见 centerPageTopStrip）。
  const centerPagePadTop = usesNativeTitlebar && sidebarCollapsed ? 'pt-12' : ''
  // 扩展中心页共用的外壳：与会话主区同款浮起卡片（见 .chat-center-page）。
  // 六个中心页共用 key="center"：React 复用同一个 div，入场动画只在「从会话页进来」时跑一次。
  // 各页各自 key 的话每次互切都是新节点 → 重播 opacity 0→1，中间几帧透出背景，就是那下闪。
  const centerPageClass = `chat-motion-view-in chat-center-page relative flex min-h-0 min-w-0 flex-1 flex-col ${centerPagePadTop}`
  const worksPageClass = `chat-center-page relative flex min-h-0 min-w-0 flex-1 flex-col ${centerPagePadTop}`

  if (chatView === 'onboarding') {
    return (
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <Suspense fallback={null}>
          <OnboardingShell
            windowControls={usesNativeTitlebar ? null : <WindowControls />}
            onComplete={onOnboardingExit}
            onSkip={onOnboardingExit}
            onSettingsChange={onSettingsChange}
          />
        </Suspense>
      </div>
    )
  }

  if (chatView === 'settings') {
    return (
      <ChatSettingsPane
        settingsRef={settingsRef}
        className={`flex min-h-0 min-w-0 flex-1 flex-col${
          !usesNativeTitlebar ? ' settings-embedded-under-strip' : ''
        }`}
        initialTab={settingsTab}
        onTabChange={onOpenEmbeddedSettings}
        reserveTrafficLightSpace={usesNativeTitlebar}
        onClose={onSettingsClose}
        onSettingsChange={onSettingsChange}
        onReady={onContentReady}
        currentConversationId={currentConversationId}
        generatingConversationIds={generatingConversationIds}
        onSelectConversation={onSelectConversation}
        onConversationDeleted={onConversationDeleted}
        onForceDropConversation={onForceDropConversation}
        onConversationsChanged={onRefreshSidebar}
        availableSkills={availableSkills}
        currentAssistantId={currentAssistantId}
        hasCurrentConversation={hasCurrentConversation}
        onStartAssistantChat={onStartAssistantChat}
        onStartBuilderChat={onStartBuilderChat}
        onApplyAssistant={onApplyAssistant}
        lang={lang}
        onOpenSettings={onOpenSettings}
        onSelectLang={onSelectLang}
        onOpenUsage={onOpenUsage}
        onOpenReleaseHighlights={onOpenReleaseHighlights}
        resolveReleaseHighlightsLabel={resolveReleaseHighlightsLabel}
        onRender={onRender}
      />
    )
  }

  if (chatView === 'plugins') {
    return (
      <div key="center" className={centerPageClass}>
        {centerPageTopStrip}
        <Suspense fallback={null}>
          <MarketPage
            heading={<PluginCenterHeading value="plugins" onChange={onSelectPluginSection} />}
            onUse={onMarketUse}
            onSkillsChanged={onSkillsChanged}
          />
        </Suspense>
      </div>
    )
  }

  if (chatView === 'skill') {
    return (
      <div key="center" className={centerPageClass}>
        {centerPageTopStrip}
        <Suspense fallback={null}>
          <SkillCenter
            heading={<PluginCenterHeading value="skill" onChange={onSelectPluginSection} />}
            onSkillsChanged={onSkillsChanged}
            projectCwd={dockWorkdir || undefined}
          />
        </Suspense>
      </div>
    )
  }

  if (chatView === 'mcp') {
    return (
      <div key="center" className={centerPageClass}>
        {centerPageTopStrip}
        <Suspense fallback={null}>
          <McpCenter
            conversationId={currentConversationId}
            heading={<PluginCenterHeading value="mcp" onChange={onSelectPluginSection} />}
          />
        </Suspense>
      </div>
    )
  }

  if (chatView === 'knowledge') {
    return (
      <div key="center" className={centerPageClass}>
        {centerPageTopStrip}
        <Suspense fallback={null}>
          <KnowledgeCenter />
        </Suspense>
      </div>
    )
  }

  if (chatView === 'media') {
    return (
      <div key="center" className={worksPageClass}>
        {centerPageTopStrip}
        <Suspense fallback={null}>
          <MediaStation onOpenSettings={onOpenChatSettings} />
        </Suspense>
      </div>
    )
  }

  if (chatView === 'notes') {
    return (
      <div key="center" className={centerPageClass}>
        {centerPageTopStrip}
        <Suspense fallback={null}>
          <NotesCenter />
        </Suspense>
      </div>
    )
  }

  if (chatView === 'groups') {
    return (
      <div key="center" className="chat-motion-view-in chat-center-page relative flex min-h-0 min-w-0 flex-1 flex-col">
        <Suspense fallback={null}>
          <BotGroupRoomView
            lang={lang}
            sidebarCollapsed={sidebarCollapsed}
            onExpandSidebar={onExpandSidebar}
            onNewConversation={onNewConversation}
            onSelectConversation={onSelectConversation}
          />
        </Suspense>
      </div>
    )
  }

  return (
    <div key="center" className={centerPageClass}>
      {centerPageTopStrip}
      <Suspense fallback={null}>
        <TasksCenter
          tab={chatView}
          onOpenConversation={onSelectConversation}
          onNewProjectChat={onNewProjectChat}
          workspaceRefreshKey={workspaceRefreshKey}
          activeConversationIds={generatingConversationIds}
          waitingConversations={waitingConversations}
          registerLeaveGuard={registerTasksLeaveGuard}
          onCreateByChat={onCreateTaskByChat}
          titlebarHost={usesNativeTitlebar ? null : automationToolbarHost}
        />
      </Suspense>
    </div>
  )
})
