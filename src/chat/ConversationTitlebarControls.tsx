import { environmentView } from '../api/environmentView'
import { DeviceEmblem } from '../components/DeviceGlyph'
import { deviceLabels } from '../components/deviceLabels'
import { useEnvironmentRuntimeSnapshot } from '../environment-runtime/public/index'
import type { ExternalModelChange } from './externalModelEffort'
import { memo, useContext, useMemo } from 'react'
import { ArrowRightLeft, Bot, ExternalLink } from 'lucide-react'
import { IconButton } from '../components/Button'
import { i18n, type Lang } from '../components/i18n'
import { BUILTIN_AGENT_RUNTIME } from './api'
import { getRouteConversationId } from './chatRoutes'
import { awaitingConversationBody, useConversationTransition } from './conversationTransitionStore'
import { SidebarCatalogContext } from './devices/useSidebarDevices'
import { AgentModelPicker } from './AgentModelPicker'
import { PermissionPicker } from './composer/PermissionPicker'
import { ExternalCliAccount } from './ExternalCliAccount'
import type { CliAccountConversation } from './useChatCliAccountScope'
import { SidebarToggleIcon } from './SidebarToggleIcon'
import { isRemoteWebSession } from '../api/remoteBridge'
import { chatTitlebarPillButtonClass, usesNativeTitlebar } from './platform'
import { WorkspaceActionsMenu, type WorkspaceEnvironment } from './dock/WorkspaceActionsMenu'
import { ConversationHistoryBranches, type HistoryBranchActions } from './ConversationHistoryBranches'
import { ChatDockTabContext } from './dock/dockPreview'
import { BotAvatar } from './bots/BotAvatar'
import { resolveBotByRef, useBotsSnapshot } from './bots/botsStore'
import type { WorkspaceUsageSource } from './dock/WorkspaceUsageSection'
import type { AgentRuntimeConfig, Conversation, ConversationContextState, DetectedExternalAgent, ThinkingLevel } from './types'

export interface PendingConversationHeaderHint {
  id: string
  title?: string
  botId?: string | null
  projectId?: string | null
  worktreePath?: string | null
  agentRuntime?: AgentRuntimeConfig | null
  providerId?: string
  model?: string
  thinkingLevel?: ThinkingLevel | null
}

export interface ConversationTitlebarControlsProps {
  readOnly?: boolean
  activeAgentRuntime: AgentRuntimeConfig
  detectingAgent?: boolean
  externalAgent?: DetectedExternalAgent
  externalAgents?: readonly DetectedExternalAgent[]
  conversation: (CliAccountConversation & Partial<Pick<Conversation, 'title' | 'messages' | 'bot_id' | 'botId' | 'moved_to' | 'movedTo'>>) | null
  conversationProjectId?: string | null
  conversationWorktreePath?: string | null
  resolvePendingConversationHint?: (conversationId: string) => PendingConversationHeaderHint | null
  draftProjectId?: string | null
  /** 有消息、或主窗已被弹出占住：锁死 kind / agent。 */
  runtimeLocked: boolean
  usesExternalRuntime: boolean
  usesChatRuntime: boolean
  activeProviderId: string
  activeModel: string
  thinkingLevel: ThinkingLevel | null
  approvalPolicy: string
  dockOpen: boolean
  uiLang: Lang
  onRuntimeChange: (runtime: AgentRuntimeConfig) => void | Promise<void>
  onExternalModelChange: ExternalModelChange
  onModelChange: (providerId: string, model: string) => void | Promise<void>
  onThinkingLevelChange: (level: ThinkingLevel | null) => void | Promise<void>
  onApprovalPolicyChange: (policy: string) => void
  onSandboxChange: (value: string) => void | Promise<void>
  /** 当前会话有运行中的回合：锁住 CLI 沙盒档位。 */
  busy: boolean
  onOpenPopout?: (conversationId: string) => void
  onOpenHandoff?: (conversationId: string) => void
  onToggleDock: () => void
  /** 会话工作目录；无项目对话也可能有（Git 仍只给项目对话）。 */
  workdir: string
  workspaceReadOnly?: boolean
  /** 关联项目名；无项目对话不显示 Git。 */
  projectName: string | null
  onOpenGitPanel: () => void
  onOpenTasks: () => void
  onOpenConversation?: (id: string) => void
  historyBranches?: HistoryBranchActions | null
  environment?: WorkspaceEnvironment | null
  usage?: WorkspaceUsageSource | null
  contextState?: ConversationContextState | null
}

/** 仅在冷加载未知目标对话期间按需挂载，避免日常聊天订阅多设备侧栏目录导致重渲。 */
function PendingShellConversationTitlebar(props: ConversationTitlebarControlsProps & {
  pendingTargetId: string
}) {
  const sidebarCatalog = useContext(SidebarCatalogContext)
  const environmentId = environmentView().environmentId
  const shellHint = useMemo<PendingConversationHeaderHint | null>(() => {
    const host = sidebarCatalog?.catalog.find(entry => entry.environmentId === environmentId)
    const thread = host?.snapshot?.threads.find(row => row.id === props.pendingTargetId)
      ?? host?.snapshot?.archivedThreads.find(row => row.id === props.pendingTargetId)
    if (!thread) return null
    const hasRuntime = Boolean(thread.externalAgentId || thread.runtimeKind || thread.providerId || thread.model || thread.botId)
    if (!hasRuntime) return null
    return {
      id: thread.id,
      title: thread.title,
      botId: thread.botId ?? null,
      projectId: thread.projectId ?? null,
      worktreePath: null,
      agentRuntime: thread.externalAgentId
        ? {
          kind: 'external',
          externalAgentId: thread.externalAgentId,
          externalModel: thread.externalModel || 'default',
          externalReasoning: thread.externalReasoning ?? null,
          externalServiceTier: thread.externalServiceTier ?? null,
          externalSandbox: null,
          externalAgentPreset: null,
        }
        : thread.runtimeKind === 'chat'
          ? { kind: 'chat', externalAgentId: null, externalModel: null, externalReasoning: null, externalSandbox: null, externalAgentPreset: null }
          : (thread.providerId || thread.model || thread.runtimeKind === 'builtin' ? BUILTIN_AGENT_RUNTIME : null),
      providerId: thread.providerId ?? '',
      model: thread.model ?? '',
      thinkingLevel: null,
    }
  }, [environmentId, props.pendingTargetId, sidebarCatalog])
  return <ConversationTitlebarControlsBody {...props} pending pendingTargetId={props.pendingTargetId} pendingHint={shellHint} />
}

/** 会话页顶栏控件。非 mac 渲染进全宽标题栏带，mac 仍留在主区 52px 顶栏。 */
export const ConversationTitlebarControls = memo(function ConversationTitlebarControls(
  props: ConversationTitlebarControlsProps,
) {
  const conversationId = props.conversation?.id ?? null
  const transition = useConversationTransition()
  const pending = awaitingConversationBody(transition, conversationId)
  const pendingTargetId = pending ? (transition.targetConversationId ?? getRouteConversationId()) : null
  const directHint = pendingTargetId ? props.resolvePendingConversationHint?.(pendingTargetId) ?? null : null
  if (pending && pendingTargetId && !directHint) {
    return <PendingShellConversationTitlebar {...props} pendingTargetId={pendingTargetId} />
  }
  return (
    <ConversationTitlebarControlsBody
      {...props}
      pending={pending}
      pendingTargetId={pendingTargetId}
      pendingHint={directHint}
    />
  )
})

function ConversationTitlebarControlsBody({
  readOnly = false,
  activeAgentRuntime,
  externalAgent,
  externalAgents,
  detectingAgent,
  conversation,
  conversationProjectId,
  conversationWorktreePath,
  draftProjectId,
  runtimeLocked,
  usesExternalRuntime,
  usesChatRuntime,
  activeProviderId,
  activeModel,
  thinkingLevel,
  approvalPolicy,
  dockOpen,
  uiLang,
  onRuntimeChange,
  onExternalModelChange,
  onModelChange,
  onThinkingLevelChange,
  onApprovalPolicyChange,
  onSandboxChange,
  busy,
  onOpenPopout,
  onOpenHandoff,
  onToggleDock,
  workdir,
  workspaceReadOnly,
  projectName,
  onOpenGitPanel,
  onOpenTasks,
  onOpenConversation,
  historyBranches,
  environment,
  usage,
  contextState,
  pending,
  pendingTargetId,
  pendingHint,
}: ConversationTitlebarControlsProps & {
  pending: boolean
  pendingTargetId: string | null
  pendingHint: PendingConversationHeaderHint | null
}) {
  // 工作区面板对所有 agent 对话可用；无项目对话里不含 Git。
  const conversationId = conversation?.id ?? null
  const { entries, states, primaryLocalEnvironmentId } = useEnvironmentRuntimeSnapshot()
  const view = environmentView()
  const enabledEntries = entries.filter(entry => entry.enabled)
  const showDeviceIdentity = enabledEntries.length > 1
  const activeDeviceEntry = enabledEntries.find(entry => entry.target.environmentId === view.environmentId)
  const deviceLabel = showDeviceIdentity && activeDeviceEntry ? deviceLabels(entries)(activeDeviceEntry) : undefined
  const deviceAllIds = showDeviceIdentity ? enabledEntries.map(entry => entry.target.environmentId) : undefined
  const deviceState = activeDeviceEntry ? states[activeDeviceEntry.target.environmentId] : undefined
  const deviceOnline = !activeDeviceEntry
    || activeDeviceEntry.target.environmentId === primaryLocalEnvironmentId
    || activeDeviceEntry.target.kind === 'PrimaryLocal'
    || !deviceState
    || deviceState.phase === 'connected'
    || deviceState.phase === 'connecting'
  const showDockTab = useContext(ChatDockTabContext)
  const { bots } = useBotsSnapshot()
  const effectiveConversationId = pending && pendingTargetId ? pendingTargetId : conversationId
  const botId = pending
    ? (pendingHint?.botId ?? null)
    : (conversation?.bot_id ?? conversation?.botId ?? null)
  const bot = resolveBotByRef(bots, { id: botId, homeConversationId: effectiveConversationId })
  const isBotConversation = Boolean(botId || bot)
  const hasPendingRuntimeHint = Boolean(
    pendingHint && (pendingHint.agentRuntime || pendingHint.providerId || pendingHint.model),
  )
  const showPendingPlaceholder = pending && !isBotConversation && !hasPendingRuntimeHint
  const displayRuntime: AgentRuntimeConfig = pending && hasPendingRuntimeHint
    ? (pendingHint?.agentRuntime ?? { kind: 'builtin', externalAgentId: null, externalModel: null, externalReasoning: null })
    : activeAgentRuntime
  const displayUsesExternal = pending && hasPendingRuntimeHint
    ? displayRuntime.kind === 'external' && !!displayRuntime.externalAgentId
    : usesExternalRuntime
  const displayUsesChat = pending && hasPendingRuntimeHint
    ? displayRuntime.kind === 'chat'
    : usesChatRuntime
  const displayExternalAgent = pending && hasPendingRuntimeHint
    ? (displayUsesExternal
      ? externalAgents?.find(agent => agent.id === displayRuntime.externalAgentId)
        ?? (externalAgent?.id === displayRuntime.externalAgentId ? externalAgent : undefined)
      : undefined)
    : externalAgent
  const displayProviderId = pending && hasPendingRuntimeHint ? (pendingHint?.providerId ?? '') : activeProviderId
  const displayModel = pending && hasPendingRuntimeHint ? (pendingHint?.model ?? '') : activeModel
  const displayThinkingLevel = pending && hasPendingRuntimeHint ? (pendingHint?.thinkingLevel ?? null) : thinkingLevel
  const displayConversationProjectId = pending && hasPendingRuntimeHint
    ? pendingHint?.projectId
    : conversationProjectId
  const displayConversationWorktreePath = pending && hasPendingRuntimeHint
    ? pendingHint?.worktreePath
    : conversationWorktreePath
  const pendingAccountConversation = useMemo<CliAccountConversation | null>(
    () => (pending && pendingTargetId ? { id: pendingTargetId, project_id: pendingHint?.projectId ?? null } : null),
    [pending, pendingTargetId, pendingHint?.projectId],
  )
  const effectiveReadOnly = readOnly || pending
  const zh = uiLang === 'zh'
  const fallbackBotLabel = (pending ? pendingHint?.title : conversation?.title)?.trim() || (zh ? '数字员工' : 'Bot')
  const showWorkspace = !displayUsesChat
  return (
    <fieldset className="contents" disabled={effectiveReadOnly}>
      <div className="flex min-w-0 items-center gap-1">
        {showPendingPlaceholder ? (
          <span role="status" aria-label={zh ? '正在加载会话模型' : 'Loading conversation model'}
            className="inline-flex h-8 min-w-0 items-center gap-2 px-2 text-xs text-[var(--text-muted)]">
            <span aria-hidden="true" className="h-3 w-24 shrink-0 rounded bg-current opacity-10" />
            {showDeviceIdentity && (
              <DeviceEmblem
                environmentId={view.environmentId}
                allIds={deviceAllIds}
                label={deviceLabel}
                online={deviceOnline}
                size={20}
                showTooltip
                tooltipSide="bottom"
                className="chat-execution-device"
              />
            )}
          </span>
        ) : isBotConversation ? (
          <>
            {bot ? (
              showDockTab ? (
                <button
                  type="button"
                  data-bot-titlebar-pill
                  onClick={() => showDockTab('bot_items')}
                  title={
                    bot.soulSummary
                      ? `${bot.name} — ${bot.soulSummary}`
                      : zh
                        ? `${bot.name} · 打开数字员工面板`
                        : `${bot.name} · Open Bot panel`
                  }
                  aria-label={zh ? `${bot.name}，打开数字员工面板` : `${bot.name}, open Bot panel`}
                  className={`${chatTitlebarPillButtonClass} max-w-full min-w-0 gap-2 px-2 text-[var(--text)]`}
                  data-tauri-drag-region="false"
                >
                  <BotAvatar avatar={bot.avatar} color={bot.color} size={22} paused={bot.paused} />
                  <span className="max-w-[200px] truncate text-[14px] font-medium tracking-[-0.01em] text-[var(--text)]">
                    {bot.name}
                  </span>
                  {bot.paused && (
                    <span className="shrink-0 text-[11px] font-normal text-[var(--text-muted)]">
                      {zh ? '已暂停' : 'Paused'}
                    </span>
                  )}
                </button>
              ) : (
                <div
                  data-bot-titlebar-pill
                  className="inline-flex h-8 min-w-0 max-w-full shrink items-center gap-2 px-2 text-[var(--text)]"
                  data-tauri-drag-region="false"
                >
                  <BotAvatar avatar={bot.avatar} color={bot.color} size={22} paused={bot.paused} />
                  <span className="max-w-[200px] truncate text-[14px] font-medium tracking-[-0.01em] text-[var(--text)]">
                    {bot.name}
                  </span>
                  {bot.paused && (
                    <span className="shrink-0 text-[11px] font-normal text-[var(--text-muted)]">
                      {zh ? '已暂停' : 'Paused'}
                    </span>
                  )}
                </div>
              )
            ) : (
              <div
                data-bot-titlebar-pill
                className="inline-flex h-8 min-w-0 max-w-full shrink items-center gap-2 px-2 text-[var(--text-muted)]"
                data-tauri-drag-region="false"
                title={fallbackBotLabel}
              >
                <Bot size={16} strokeWidth={1.75} className="shrink-0" aria-hidden="true" />
                <span className="max-w-[200px] truncate text-[14px] font-medium tracking-[-0.01em] text-[var(--text)]">
                  {fallbackBotLabel}
                </span>
              </div>
            )}
            {showDeviceIdentity && (
              <div className="shrink-0" data-tauri-drag-region="false">
                <DeviceEmblem
                  environmentId={view.environmentId}
                  allIds={deviceAllIds}
                  label={deviceLabel}
                  online={deviceOnline}
                  size={20}
                  hitSize={28}
                  showTooltip
                  tooltipSide="bottom"
                  className="chat-execution-device"
                  testId="titlebar-device-emblem"
                />
              </div>
            )}
          </>
        ) : (
          <>
            <div className="min-w-0 max-w-full shrink" data-tauri-drag-region="false">
              <AgentModelPicker
                agentRuntime={displayRuntime}
                conversationId={effectiveConversationId}
                conversationProjectId={displayConversationProjectId}
                conversationWorktreePath={displayConversationWorktreePath}
                draftProjectId={pending ? null : draftProjectId}
                deviceLabel={deviceLabel}
                deviceEnvironmentId={showDeviceIdentity ? view.environmentId : undefined}
                deviceAllIds={deviceAllIds}
                deviceOnline={deviceOnline}
                locked={pending || runtimeLocked}
                busy={busy}
                readOnly={effectiveReadOnly}
                providerId={displayProviderId}
                model={displayModel}
                thinkingLevel={displayThinkingLevel}
                onRuntimeChange={onRuntimeChange}
                onModelChange={onModelChange}
                onExternalModelChange={onExternalModelChange}
                onThinkingLevelChange={onThinkingLevelChange}
              />
            </div>
            <div className="shrink-0" data-tauri-drag-region="false">
              <PermissionPicker
                conversationId={effectiveConversationId}
                agentRuntime={displayRuntime}
                externalAgent={displayExternalAgent}
                approvalPolicy={approvalPolicy}
                onApprovalPolicyChange={onApprovalPolicyChange}
                onSandboxChange={onSandboxChange}
                sandboxLocked={busy}
              />
            </div>
            {displayUsesExternal && (
              <div className="shrink-0" data-tauri-drag-region="false">
                <ExternalCliAccount
                  agent={displayExternalAgent}
                  selectedAgentId={displayExternalAgent || detectingAgent ? displayRuntime.externalAgentId : null}
                  conversation={pending ? pendingAccountConversation : conversation}
                  draftProjectId={pending ? null : draftProjectId}
                />
              </div>
            )}
            {showDeviceIdentity && (
              <div className="shrink-0" data-tauri-drag-region="false">
                <DeviceEmblem
                  environmentId={view.environmentId}
                  allIds={deviceAllIds}
                  label={deviceLabel}
                  online={deviceOnline}
                  size={20}
                  hitSize={28}
                  showTooltip
                  tooltipSide="bottom"
                  className="chat-execution-device"
                  testId="titlebar-device-emblem"
                />
              </div>
            )}
          </>
        )}
      </div>
      <div className="min-w-5 flex-1" data-tauri-drag-region />
      <div className="flex min-w-0 shrink items-center justify-end gap-1">
        {conversationId && !(conversation?.moved_to ?? conversation?.movedTo) && onOpenHandoff && (
          <div className="shrink-0" data-tauri-drag-region="false">
            <IconButton
              label={zh ? '在另一台设备上继续' : 'Continue on another machine'}
              size="sm"
              variant="ghost"
              onClick={() => onOpenHandoff(conversationId)}
            >
              <ArrowRightLeft size={15} strokeWidth={1.75} />
            </IconButton>
          </div>
        )}
        {conversationId && onOpenPopout && !isRemoteWebSession() && (
          <div className="shrink-0" data-tauri-drag-region="false">
            <IconButton
              label={i18n[uiLang].chatOpenInNewWindow}
              size="sm"
              variant="ghost"
              onClick={() => onOpenPopout(conversationId)}
            >
              <ExternalLink size={15} strokeWidth={1.75} />
            </IconButton>
          </div>
        )}
        {!showWorkspace && conversationId && historyBranches && (
          <ConversationHistoryBranches conversationId={conversationId} lang={uiLang} {...historyBranches} />
        )}
        {showWorkspace && (
          <WorkspaceActionsMenu workdir={workdir} projectName={projectName} conversationId={conversationId}
            conversationMessages={conversation?.messages} externalAgentId={activeAgentRuntime.kind === 'external' ? activeAgentRuntime.externalAgentId ?? undefined : undefined}
            dockOpen={dockOpen} lang={uiLang} readOnly={readOnly || workspaceReadOnly} onOpenGitPanel={onOpenGitPanel} onOpenTasks={onOpenTasks} onOpenConversation={onOpenConversation} historyBranches={historyBranches} environment={environment} usage={usage} contextState={contextState} />
        )}
        {usesNativeTitlebar && !usesChatRuntime && !dockOpen && (
          <div className="shrink-0" data-tauri-drag-region="false">
            <IconButton
              label={i18n[uiLang].dockToggle}
              size="sm"
              variant="ghost"
              onClick={onToggleDock}
              className="group"
              aria-expanded={dockOpen}
            >
              <SidebarToggleIcon side="right" open={dockOpen} />
            </IconButton>
          </div>
        )}
      </div>
    </fieldset>
  )
}
