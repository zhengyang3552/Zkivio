import { lazy, Suspense, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { X } from 'lucide-react'
import { getSettingsCached, subscribeSettings } from '../../api/settingsCache'
import { configureChatProtocolFilter } from '../../api/chatProtocol'
import { InputBar } from '../InputBar'
import { PendingInteractionSlot } from '../PendingInteractionSlot'
import { DelegationOrigin } from '../subagents/DelegationConversationStatus'
import { useStreamCoarse } from '../streamingStore'
import { useBackgroundTaskWait } from '../subagents/useBackgroundTaskWait'
import { SubagentSidebar } from '../subagents/AgentHub'
import { useDockSubagent } from '../hooks/useDockSubagent'
import { GoalCard } from '../subagents/GoalCard'
import { composerGoal } from '../subagents/goalPresentation'
import { ChatTitlebar } from '../ChatTitlebar'
import { usesNativeTitlebar } from '../platform'
import { IconButton } from '../../components/Button'
import { ensureLocale, isLocaleLoaded, LangContext, useLocale, type Lang } from '../../components/i18n'
import { getPopoutConversationId } from './popoutRoutes'
import { PopoutTitlebar } from './PopoutTitlebar'
import { usePopoutSession } from './usePopoutSession'
import { AppDialogHost } from '../../components/AppDialog'
import { AsyncQuestionsContext } from '../asyncQuestionsContext'
import { BotDirectHistoryProvider, BotDirectHistorySurface } from '../bots/BotDirectHistory'

const popoutConversationId = getPopoutConversationId()
if (popoutConversationId) configureChatProtocolFilter(popoutConversationId)

const MessageList = lazy(() => import('../MessageList').then((module) => ({
  default: module.MessageList,
})))

function MessageListLoading() {
  return (
    <div className="chat-themed-surface flex flex-1 items-center justify-center">
      <div className="h-5 w-5 animate-spin rounded-full border-2 border-neutral-300 border-t-neutral-800 dark:border-t-neutral-200" />
    </div>
  )
}

type ChatPopoutProps = {
  onContentReady?: () => void
}

function ChatPopoutBody({
  conversationId,
  lang,
}: {
  conversationId: string
  lang: Lang
}) {
  const t = useLocale(lang)
  const session = usePopoutSession(conversationId, lang)
  const { streaming, streamFrozen } = useStreamCoarse()
  const stopBackgroundWait = useBackgroundTaskWait(streaming || streamFrozen || !session.conversation ? null : conversationId, lang)
  const subagent = useDockSubagent(conversationId)
  const visibleGoal = composerGoal(session.conversation?.goal_state ?? session.conversation?.goalState,
    session.conversation?.messages ?? [])
  const titlebar = (
    <PopoutTitlebar
      conversation={session.conversation}
      runtime={session.runtime}
      externalAgent={session.externalAgent}
      usesExternalRuntime={session.usesExternalRuntime}
      approvalPolicy={session.approvalPolicy}
      onRuntimeChange={session.handleRuntimeChange}
      onModelChange={session.handleModelChange}
      onExternalModelChange={session.handleExternalModelChange}
      onThinkingLevelChange={session.handleThinkingLevelChange}
      onApprovalPolicyChange={session.handleApprovalPolicyChange}
      onSandboxChange={session.handleSandboxChange}
      busy={Boolean(session.inputBarProps.disabled)}
      workdir={session.workdir}
      projectName={session.projectName}
      onOpenConversation={session.messageListProps.onOpenConversation}
      historyBranches={session.conversation && !session.usesExternalRuntime ? {
        revision: session.conversation.revision,
        disabled: Boolean(session.inputBarProps.disabled),
        onSwitch: session.handleSwitchBranch,
      } : null}
      lang={lang}
    />
  )
  const pane = session.loadError ? (
    <div className="flex min-h-0 flex-1 items-center justify-center px-6 text-center text-[13px] text-neutral-500">
      {session.loadError}
    </div>
  ) : (
    <>
      <DelegationOrigin conversationId={session.conversation ? conversationId : null} lang={lang}
        onOpenConversation={session.messageListProps.onOpenConversation} />
      {session.streamError && (
        <div className="shrink-0 px-4 pt-2 text-center text-[12px] text-danger">
          {session.streamError}
        </div>
      )}
      {session.hookWarning && (() => {
        const hookText = `${t.chatHookFailed
          .replace('{name}', session.hookWarning.hookName || session.hookWarning.event)
          .replace('{event}', session.hookWarning.event)} · ${session.hookWarning.message}`
        return (
          <div className="flex items-center gap-2 px-4 pt-2">
            <div className="flex min-w-0 flex-1 items-center gap-2 rounded-md bg-amber-50 px-2.5 py-1.5 text-[11px] leading-4 text-amber-700 dark:bg-amber-400/10 dark:text-amber-200">
              <span className="min-w-0 flex-1 truncate whitespace-nowrap" title={hookText}>
                {hookText}
              </span>
              <IconButton
                size="xs"
                variant="ghost"
                label={t.chatHookDismiss}
                onClick={session.dismissHookWarning}
              >
                <X size={12} />
              </IconButton>
            </div>
          </div>
        )
      })()}
      <Suspense fallback={<MessageListLoading />}>
        <MessageList key={conversationId} {...session.messageListProps} waitingForBackgroundTasks={Boolean(stopBackgroundWait)} />
      </Suspense>
      {!session.cancellingInteractions && (
        <PendingInteractionSlot
          snapshot={session.interactionSnapshot}
          activeAgentRuntime={session.runtime}
          onResolveToolConfirm={session.resolvePendingToolConfirm}
          onResolveSessionConsent={session.resolveSessionConsent}
          onDismissUserPrompt={session.dismissPendingUserPrompt}
          onPersistApprovedSandbox={session.persistApprovedExternalSandbox}
        />
      )}
      <InputBar {...session.inputBarProps} onStopBackgroundWait={stopBackgroundWait}
        goalSlot={visibleGoal && (
          <GoalCard
            goal={visibleGoal}
            onEdit={session.editGoal}
            onPause={session.pauseGoal}
            onResume={session.resumeGoal}
            onCancel={session.cancelGoal}
          />
        )} />
    </>
  )

  return (
    <AsyncQuestionsContext.Provider value={session.asyncQuestionsValue}>
    <BotDirectHistoryProvider botId={session.conversation?.bot_id ?? session.conversation?.botId ?? null} conversationId={conversationId}
      onOpenTopic={session.messageListProps.onOpenConversation}>
    <div className={`chat-window-shell${usesNativeTitlebar ? ' chat-window-shell--native-titlebar' : ''}`}>
      {!usesNativeTitlebar && titlebar}
      <div className="flex min-h-0 w-full flex-1">
        <div className="chat-motion-pane-in chat-main-pane chat-main-pane--lone relative flex min-w-0 flex-1 flex-col">
          {usesNativeTitlebar && titlebar}
          <BotDirectHistorySurface>{pane}</BotDirectHistorySurface>
        </div>
        {subagent.selection && <aside className="flex min-h-0 w-[min(48%,24rem)] shrink-0 flex-col border-l border-[var(--color-border)]">
          <SubagentSidebar key={subagent.selection.agentId} target={subagent.selection} conversationTitle={session.conversation?.title} onBack={subagent.close} />
        </aside>}
      </div>
    </div>
    </BotDirectHistoryProvider>
    </AsyncQuestionsContext.Provider>
  )
}

export default function ChatPopout({ onContentReady }: ChatPopoutProps) {
  const [lang, setLang] = useState<Lang>('zh')
  const readyRef = useRef(false)

  useLayoutEffect(() => {
    if (popoutConversationId) configureChatProtocolFilter(popoutConversationId)
  }, [])

  useLayoutEffect(() => {
    if (readyRef.current) return
    readyRef.current = true
    onContentReady?.()
  }, [onContentReady])

  useEffect(() => {
    let active = true
    let gen = 0
    const applyLang = (nextLang: Lang) => {
      const current = ++gen
      if (isLocaleLoaded(nextLang)) {
        setLang(nextLang)
        return
      }
      void ensureLocale(nextLang).catch(() => {}).then(() => {
        if (active && current === gen) setLang(nextLang)
      })
    }
    void getSettingsCached().then((settings) => {
      applyLang((settings.settingsLanguage as Lang) || 'zh')
    }).catch(() => {})
    const unsubscribe = subscribeSettings((next) => {
      applyLang((next.settingsLanguage as Lang) || 'zh')
    })
    return () => {
      active = false
      gen += 1
      unsubscribe()
    }
  }, [])

  if (!popoutConversationId) {
    return (
      <div className={`chat-window-shell${usesNativeTitlebar ? ' chat-window-shell--native-titlebar' : ''}`}>
        {!usesNativeTitlebar && (
          <ChatTitlebar
            hideNav
            sidebarExpanded={false}
            onToggleSidebar={() => {}}
            onNewConversation={() => {}}
          />
        )}
        <div className="flex min-h-0 w-full flex-1">
          <div className="chat-main-pane chat-main-pane--lone relative flex min-w-0 flex-1 flex-col">
            <div className="flex flex-1 items-center justify-center px-6 text-center text-[13px] text-neutral-500">
              无法打开独立对话窗口：缺少对话 id
            </div>
          </div>
        </div>
      </div>
    )
  }

  return (
    <LangContext.Provider value={lang}>
      <ChatPopoutBody conversationId={popoutConversationId} lang={lang} />
      <AppDialogHost />
    </LangContext.Provider>
  )
}
