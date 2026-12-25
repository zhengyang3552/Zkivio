import { lazy, memo, Profiler, Suspense, useCallback, useContext, type ProfilerOnRenderCallback, type Ref } from 'react'
import type { Lang } from '../components/i18n'
import type { SettingsShellHandle, SettingsTab } from '../settings/public/shell'
import { ChatRouteActiveContext } from './chatRouteActiveContext'
import { SettingsNavFooter, type ConversationSelectionScope } from './Sidebar'
import type { ChatAssistant, ConversationListItem, ConversationSearchHit, SkillMeta } from './types'

const SettingsShell = lazy(() => import('../settings/public/shell').then((module) => ({
  default: module.SettingsShell,
})))

const SessionCenter = lazy(() => import('./public/sessionCenter').then((module) => ({
  default: module.SessionCenter,
})))

const ChatMarkdown = lazy(() => import('./public/markdown').then((module) => ({
  default: module.ChatMarkdown,
})))

const AssistantCenter = lazy(() => import('./centers/AssistantCenter').then((module) => ({
  default: module.AssistantCenter,
})))

export interface ChatSettingsPaneProps {
  settingsRef: Ref<SettingsShellHandle>
  className: string
  initialTab: SettingsTab
  onTabChange: (tab: SettingsTab) => void
  reserveTrafficLightSpace: boolean
  onClose: () => void
  onSettingsChange: () => void
  onReady: () => void
  currentConversationId?: string
  generatingConversationIds: ReadonlySet<string>
  onSelectConversation: (
    id: string,
    conversation?: ConversationListItem | ConversationSearchHit,
    scope?: ConversationSelectionScope,
  ) => void
  onConversationDeleted: () => void
  onForceDropConversation: (id: string) => void
  onConversationsChanged: () => void
  availableSkills: SkillMeta[]
  currentAssistantId: string | null
  hasCurrentConversation: boolean
  onStartAssistantChat: (assistant: ChatAssistant) => unknown
  onStartBuilderChat: () => unknown
  onApplyAssistant: (assistantId: string | null) => unknown
  lang: Lang
  onOpenSettings: (tab?: 'about') => void
  onSelectLang: (lang: Lang) => void
  onOpenUsage: () => void
  onOpenReleaseHighlights: (appVersion: string) => void
  resolveReleaseHighlightsLabel: (appVersion: string, lang: Lang) => string | undefined
  onRender: ProfilerOnRenderCallback
}

/** 设置区的独立渲染边界。侧栏折叠、聊天流式状态变化不应重新执行设置页大树。 */
export const ChatSettingsPane = memo(function ChatSettingsPane({
  settingsRef,
  className,
  initialTab,
  onTabChange,
  reserveTrafficLightSpace,
  onClose,
  onSettingsChange,
  onReady,
  currentConversationId,
  generatingConversationIds,
  onSelectConversation,
  onConversationDeleted,
  onForceDropConversation,
  onConversationsChanged,
  availableSkills,
  currentAssistantId,
  hasCurrentConversation,
  onStartAssistantChat,
  onStartBuilderChat,
  onApplyAssistant,
  lang,
  onOpenSettings,
  onSelectLang,
  onOpenUsage,
  onOpenReleaseHighlights,
  resolveReleaseHighlightsLabel,
  onRender,
}: ChatSettingsPaneProps) {
  const active = useContext(ChatRouteActiveContext)
  const renderSessionCenter = useCallback((sessionLang: Lang) => (
    <Suspense fallback={null}>
      <SessionCenter
        lang={sessionLang}
        currentConversationId={currentConversationId}
        generatingConversationIds={generatingConversationIds}
        onSelectConversation={onSelectConversation}
        onConversationDeleted={onConversationDeleted}
        onForceDropConversation={onForceDropConversation}
        onConversationsChanged={onConversationsChanged}
      />
    </Suspense>
  ), [
    currentConversationId,
    generatingConversationIds,
    onConversationDeleted,
    onConversationsChanged,
    onForceDropConversation,
    onSelectConversation,
  ])

  const renderAssistantCenter = useCallback(() => {
    const closeSettingsIfAllowed = async () => {
      const shell = settingsRef && typeof settingsRef === 'object' ? settingsRef.current : null
      return shell ? await shell.requestClose() : true
    }
    return (
      <Suspense fallback={null}>
        <AssistantCenter
          skills={availableSkills}
          currentAssistantId={currentAssistantId}
          onStartAssistantChat={(assistant) => {
            void (async () => {
              if (await closeSettingsIfAllowed()) await onStartAssistantChat(assistant)
            })()
          }}
          onStartBuilder={() => {
            void (async () => {
              if (await closeSettingsIfAllowed()) await onStartBuilderChat()
            })()
          }}
          onApplyAssistant={hasCurrentConversation ? (assistantId) => void onApplyAssistant(assistantId) : undefined}
        />
      </Suspense>
    )
  }, [
    availableSkills,
    currentAssistantId,
    hasCurrentConversation,
    onApplyAssistant,
    onStartAssistantChat,
    onStartBuilderChat,
    settingsRef,
  ])

  const renderReleaseNotes = useCallback((markdown: string) => (
    <Suspense fallback={<p>{markdown}</p>}>
      <ChatMarkdown content={markdown} />
    </Suspense>
  ), [])

  // 首次懒加载期间先挂好同构双栏外壳，保证半透明模式下左栏 scrim 与右栏阅读底色零闪白。
  const fallback = (
    <div className={className}>
      <div
        className={`settings-embedded kv flex min-h-0 min-w-0 flex-1${
          reserveTrafficLightSpace ? ' settings-embedded--traffic-safe' : ''
        }`}
      >
        <aside className="settings-embedded-nav" />
        <main className="kv-content settings-embedded-main" />
      </div>
    </div>
  )

  return (
    <Suspense fallback={fallback}>
      <div className={className}>
        <Profiler id="SettingsShell" onRender={onRender}>
          <SettingsShell
            ref={settingsRef}
            variant="embedded"
            active={active}
            initialTab={initialTab}
            onTabChange={onTabChange}
            reserveTrafficLightSpace={reserveTrafficLightSpace}
            onClose={onClose}
            onSettingsChange={onSettingsChange}
            onReady={onReady}
            renderSessionCenter={renderSessionCenter}
            renderAssistantCenter={renderAssistantCenter}
            navFooter={<SettingsNavFooter lang={lang} onOpenSettings={onOpenSettings} onSelectLang={onSelectLang} onOpenUsage={onOpenUsage} />}
            renderReleaseNotes={renderReleaseNotes}
            onOpenReleaseHighlights={onOpenReleaseHighlights}
            resolveReleaseHighlightsLabel={resolveReleaseHighlightsLabel}
          />
        </Profiler>
      </div>
    </Suspense>
  )
})
