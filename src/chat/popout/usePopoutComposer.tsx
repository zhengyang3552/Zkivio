import { useCallback, useEffect, useMemo, useRef, useState, type Dispatch, type SetStateAction } from 'react'
import {
  api,
  builtinWebSearchSupported,
  isTauriRuntime,
  resolveProviderWebSearchMode,
} from '../../api/tauri'
import { i18n, type Lang } from '../../components/i18n'
import { notifyError } from '../../components/appNoticeStore'
import { botDirectMessageRef, isBotSyntheticUserMessage } from '../../api/botContracts'
import { chatApi, type AgentRuntimeConfig } from '../api'
import { loadLastWebSearchMode } from '../composer/composerPreferences'
import { isPlainBlankConversation } from '../conversationFields'
import { ContextIndicator } from '../ContextIndicator'
import { isPartialConversation, mergeConversationMetadata } from '../conversationHistoryWindow'
import { useChatToolIndicator } from '../hooks/useChatToolIndicator'
import { useConversationContext, useRefreshContextOnSettingsChange } from '../hooks/useConversationContext'
import { useConversationMetaMutations } from '../hooks/useConversationMetaMutations'
import type { ComposerDraftSetters } from '../hooks/useComposerDraft'
import type { InputBarProps } from '../InputBar'
import {
  deriveDshPresetModes,
  derivePermissionModes,
  useDshCustomPresets,
} from '../composer/permissionModes'
import { normalizeSkill, resolveSendSkillId, skillRecommendedTools, skillsForExpert } from '../centers/skillSelection'
import { setCoarse as setStreamCoarse } from '../streamingStore'
import { findUnavailableRecommendedTools } from '../toolAvailability'
import type {
  AdditionalDirectory,
  AgentPlanMode,
  ChatAssistant,
  ChatProject,
  ChatSet,
  Conversation,
  DetectedExternalAgent,
  ModelRef,
  PendingAttachment,
  SkillMeta,
  WebSearchMode,
} from '../types'

function additionalDirectoriesOf(conversation: Conversation | null | undefined): AdditionalDirectory[] {
  return conversation?.additional_directories ?? conversation?.additionalDirectories ?? []
}

const EMPTY_STRINGS: string[] = []
const EMPTY_REPLY_MODELS: ModelRef[] = []
const EMPTY_MESSAGES: Conversation['messages'] = []
const noop = () => {}

const NOOP_DRAFT_SETTERS: Pick<
  ComposerDraftSetters,
  | 'setProviderModel' | 'setThinkingLevel' | 'setWebSearchMode' | 'setReplyModels'
  | 'setKnowledgeBaseIds' | 'setForceKnowledgeSearch' | 'setAdditionalDirectories' | 'setAgentRuntime'
> = {
  setProviderModel: noop,
  setThinkingLevel: noop,
  setWebSearchMode: noop,
  setReplyModels: noop,
  setKnowledgeBaseIds: noop,
  setForceKnowledgeSearch: noop,
  setAdditionalDirectories: noop,
  setAgentRuntime: noop,
}

type UsePopoutComposerArgs = {
  conversation: Conversation | null
  setConversation: Dispatch<SetStateAction<Conversation | null>>
  conversationId: string
  lang: Lang
  displayMessages: Conversation['messages']
  streaming: boolean
  usesChatRuntime: boolean
  usesExternalRuntime: boolean
  runtime: AgentRuntimeConfig
  detectedExternalAgents: DetectedExternalAgent[]
  onSend: (
    content: string,
    attachments: PendingAttachment[],
    options?: Parameters<InputBarProps['onSend']>[2] & { attachmentSkillId?: string | null },
  ) => ReturnType<InputBarProps['onSend']>
  onSendWhileRunning?: InputBarProps['onSendWhileRunning']
  runningSubmitMode?: InputBarProps['runningSubmitMode']
  canSteerWhileRunning?: InputBarProps['canSteerWhileRunning']
  onCancel: () => void
  cancelVisible: boolean
  cancelling: boolean
  disabled: boolean
}

export type UsePopoutComposerResult = InputBarProps & {
  contextCompressing: boolean
  animateClearBoundaryId: string | null
  projectName: string | null
  approvalPolicy: string
  setApprovalPolicy: (policy: string) => Promise<void>
  savingSelection: boolean
  changeModel: (providerId: string, model: string) => Promise<void>
  changeThinkingLevel: (level: import('../types').ThinkingLevel | null) => Promise<void>
  changeRuntime: (runtime: AgentRuntimeConfig) => Promise<void>
  changeExternalModel: (model: string, reasoning?: string | null, serviceTier?: string | null) => Promise<void>
  changeExternalSandbox: (sandbox: string) => Promise<void>
  persistApprovedExternalSandbox: (conversationId: string, runtime: AgentRuntimeConfig, sandbox: string) => Promise<void>
  editGoal: (objective: string) => Promise<void>
  pauseGoal: () => Promise<void>
  resumeGoal: () => Promise<void>
  cancelGoal: () => Promise<void>
  refreshContextStats: (conversationId?: string) => Promise<void>
  compressConversation: (conversationId: string) => Promise<import('../types').ContextCompactionResult>
}

export function usePopoutComposer({
  conversation,
  setConversation,
  conversationId,
  lang,
  displayMessages,
  streaming,
  usesChatRuntime,
  usesExternalRuntime,
  runtime,
  detectedExternalAgents,
  onSend,
  onSendWhileRunning,
  runningSubmitMode,
  canSteerWhileRunning,
  onCancel,
  cancelVisible,
  cancelling,
  disabled,
}: UsePopoutComposerArgs): UsePopoutComposerResult {
  const conversationIdRef = useRef<string | null>(conversationId)
  conversationIdRef.current = conversationId
  const currentConversationRef = useRef<Conversation | null>(conversation)
  currentConversationRef.current = conversation

  const loadedId = conversation?.id
  const activeConversation = loadedId === conversationId ? conversation : null
  const projectId = conversation?.project_id ?? conversation?.projectId ?? null
  const setId = conversation?.set_id ?? conversation?.setId ?? null
  const botId = conversation?.bot_id ?? conversation?.botId ?? null
  const storedActiveSkillId = conversation?.active_skill_id ?? conversation?.activeSkillId ?? null

  const [catalog, setCatalog] = useState<{ conversationId: string; skills: SkillMeta[] } | null>(null)
  const [boundProject, setBoundProject] = useState<ChatProject | null>(null)
  const [boundSet, setBoundSet] = useState<ChatSet | null>(null)

  const applyConversationMeta = useCallback((updated: Conversation) => {
    setConversation((prev) => {
      if (!prev || prev.id !== updated.id || updated.revision < prev.revision) return prev
      return mergeConversationMetadata(prev, updated)
    })
  }, [setConversation])

  const applyConversationIfCurrent = useCallback((expectedId: string, updated: Conversation) => {
    if (conversationIdRef.current !== expectedId) return false
    setConversation((prev) => (prev?.id === updated.id && prev.revision > updated.revision ? prev : updated))
    return true
  }, [setConversation])

  const setStreamErrorForConversation = useCallback((targetId: string, message: string) => {
    if (conversationIdRef.current === targetId) {
      setStreamCoarse({ streamError: message })
    }
  }, [])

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
    setApprovalPolicy,
    toggleMcpServer: handleToggleMcpServer,
  } = useChatToolIndicator({
    projectId: botId ? null : projectId,
    onSettingsChange: noop,
  })

  const {
    contextState,
    contextLoading,
    contextError,
    compactingConversationIds,
    animateClearBoundaryId,
    refreshContextStats,
    refreshCurrent: handleRefreshContext,
    compressCurrent: handleCompressContext,
    compressConversation,
    clearCurrent: handleClearContext,
  } = useConversationContext({
    currentConversation: activeConversation,
    currentConversationIdRef: conversationIdRef,
    setCurrentConversation: setConversation,
    refreshSidebar: noop,
  })
  const contextCompressing = compactingConversationIds.has(conversationId)

  useRefreshContextOnSettingsChange(activeConversation, refreshContextStats)

  const {
    savingSelection,
    changeModel,
    changeThinkingLevel,
    setWebSearchMode: handleSetWebSearchMode,
    changeReplyModels: handleChangeReplyModels,
    changeKnowledgeBaseIds: handleChangeKnowledgeBaseIds,
    changeAdditionalDirectories: handleChangeAdditionalDirectories,
    toggleForceKnowledgeSearch: handleToggleForceKnowledgeSearch,
    changeRuntime,
    changeExternalModel,
    changeExternalSandbox,
    changeExternalPreset: handleExternalPresetChange,
    persistApprovedExternalSandbox,
    editGoal,
    pauseGoal,
    resumeGoal,
    cancelGoal,
  } = useConversationMetaMutations({
    currentConversationRef,
    activeAgentRuntime: runtime,
    draft: NOOP_DRAFT_SETTERS,
    draftForceKnowledgeSearch: false,
    applyConversationMeta,
    applyConversationIfCurrent,
    setStreamErrorForConversation,
  })

  const dshCustomPresets = useDshCustomPresets(runtime)
  const composerModes = useMemo(
    () => derivePermissionModes({
      target: 'composer',
      agentRuntime: runtime,
      agents: detectedExternalAgents,
    }),
    [runtime, detectedExternalAgents],
  )
  const composerPresets = useMemo(
    () => deriveDshPresetModes(runtime, dshCustomPresets),
    [runtime, dshCustomPresets],
  )

  useEffect(() => {
    if (!projectId) {
      setBoundProject(null)
      return
    }
    let cancelled = false
    void chatApi.getProjects().then((projects) => {
      if (!cancelled) setBoundProject(projects.find((project) => project.id === projectId) ?? null)
    }).catch(() => {
      if (!cancelled) setBoundProject(null)
    })
    return () => {
      cancelled = true
    }
  }, [projectId])

  useEffect(() => {
    if (!setId) {
      setBoundSet(null)
      return
    }
    let cancelled = false
    void chatApi.getSets().then((sets) => {
      if (!cancelled) setBoundSet(sets.find((item) => item.id === setId) ?? null)
    }).catch(() => {
      if (!cancelled) setBoundSet(null)
    })
    return () => {
      cancelled = true
    }
  }, [setId])

  useEffect(() => {
    if (!isTauriRuntime()) return
    let cancelled = false
    void api.chatSessionSkills(conversationId).then((result) => {
      if (cancelled) return
      setCatalog(result.success ? { conversationId, skills: result.skills.map(normalizeSkill) } : null)
    }).catch(() => {
      if (!cancelled) setCatalog(null)
    })
    return () => {
      cancelled = true
    }
  }, [conversationId])

  const handleStopCompression = useCallback(() => {
    void chatApi.cancelStream(conversationId).catch((err) => {
      setStreamErrorForConversation(conversationId, String(err))
    })
  }, [conversationId, setStreamErrorForConversation])

  const openMainSettings = useCallback(() => {
    void api.openSettingsWindow()
  }, [])

  const handleSelectSet = useCallback(async (set: ChatSet | null) => {
    try {
      const next = await chatApi.updateConversation(conversationId, {
        setId: set?.id ?? null,
      })
      if (conversationIdRef.current !== conversationId) return
      applyConversationMeta(next)
      setBoundSet(set)
    } catch (err) {
      notifyError(err instanceof Error ? err.message : String(err))
    }
  }, [applyConversationMeta, conversationId])

  const handleSelectAssistant = useCallback(async (assistant: ChatAssistant | null) => {
    try {
      const next = await chatApi.updateConversation(conversationId, {
        assistantId: assistant?.id ?? '',
      })
      if (conversationIdRef.current !== conversationId) return
      applyConversationMeta(next)
      if (assistant) void refreshContextStats(conversationId)
    } catch (err) {
      notifyError(err instanceof Error ? err.message : String(err))
    }
  }, [applyConversationMeta, conversationId, refreshContextStats])

  const handleAgentPlanModeChange = useCallback(async (mode: AgentPlanMode) => {
    try {
      const next = await chatApi.setAgentPlanMode(conversationId, mode)
      if (conversationIdRef.current !== conversationId) return
      applyConversationMeta(next)
      void refreshContextStats(conversationId)
    } catch (err) {
      notifyError(err instanceof Error ? err.message : String(err))
    }
  }, [applyConversationMeta, conversationId, refreshContextStats])

  const handleComposerModeChange = useCallback(async (value: string) => {
    if (usesExternalRuntime) {
      await changeExternalSandbox(value)
    }
  }, [changeExternalSandbox, usesExternalRuntime])

  const assistantSnapshot = conversation?.assistant_snapshot ?? conversation?.assistantSnapshot ?? null
  const enabledSkills = useMemo(() => {
    if (loadedId !== conversationId || catalog?.conversationId !== conversationId) return []
    return skillsForExpert(catalog.skills.filter(skill => !disabledSkillIds.includes(skill.id)), assistantSnapshot)
  }, [assistantSnapshot, catalog, conversationId, disabledSkillIds, loadedId])
  const send = useCallback<InputBarProps['onSend']>((content, attachments, options) => onSend(
    content, attachments, {
      ...options,
      attachmentSkillId: resolveSendSkillId(enabledSkills, storedActiveSkillId, usesChatRuntime),
    },
  ), [enabledSkills, onSend, storedActiveSkillId, usesChatRuntime])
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
  const effectiveSkill = useMemo(
    () => (storedActiveSkillId
      ? enabledSkills.find((skill) => skill.id === storedActiveSkillId) ?? null
      : null),
    [enabledSkills, storedActiveSkillId],
  )
  const recommendedTools = skillRecommendedTools(effectiveSkill)
  const unavailableRecommendedTools = useMemo(
    () => findUnavailableRecommendedTools(recommendedTools, enabledTools, toolDiscoveryPending),
    [enabledTools, recommendedTools, toolDiscoveryPending],
  )
  const toolStatusHint = useMemo(() => {
    if (toolsDisabledReason && (enabledToolCount ?? 0) === 0 && (toolsRequested || recommendedTools.length > 0)) {
      return recommendedTools.length > 0
        ? `当前 Skill 需要工具，但${toolsDisabledReason}`
        : toolsDisabledReason
    }
    if (unavailableRecommendedTools.length > 0) {
      return `当前 Skill 推荐的工具不可用：${unavailableRecommendedTools.slice(0, 3).join(', ')}`
    }
    return ''
  }, [enabledToolCount, recommendedTools.length, toolsDisabledReason, toolsRequested, unavailableRecommendedTools])

  const conversationBlank = isPlainBlankConversation(conversation)
  const activeProviderId = conversation?.provider_id ?? ''
  const explicitWebSearch = conversation?.webSearchMode ?? conversation?.web_search_mode
  const requestedWebSearchMode: WebSearchMode = explicitWebSearch
    || loadLastWebSearchMode()
    || (webSearchEnabled ? 'third_party' : 'off')
  const webSearchMode = resolveProviderWebSearchMode(
    requestedWebSearchMode,
    providerOAuthTypes[activeProviderId],
  )
  const activeBuiltinWebSearchSupported = useMemo(
    () => builtinWebSearchSupported(
      providerApiFormats[activeProviderId],
      providerBaseUrls[activeProviderId],
      providerOAuthTypes[activeProviderId],
    ),
    [activeProviderId, providerApiFormats, providerBaseUrls, providerOAuthTypes],
  )
  const currentAssistant = assistantSnapshot
    ? { id: assistantSnapshot.id, name: assistantSnapshot.name }
    : null
  const storedMessages = conversation?.messages ?? EMPTY_MESSAGES
  const displayMessageCount = displayMessages.length
  const lastDisplayMessageId = displayMessages[displayMessageCount - 1]?.id
  const contextSlot = useMemo(
    () => (
      <ContextIndicator
        model={usesExternalRuntime ? runtime.externalModel : conversation?.model}
        providerId={usesExternalRuntime ? undefined : conversation?.provider_id}
        contextState={contextState}
        sessionUsage={conversation?.history_usage}
        usageMessages={storedMessages}
        apiFormats={providerApiFormats}
        messageCount={displayMessageCount}
        lastMessageId={lastDisplayMessageId}
        loading={contextLoading}
        compressing={contextCompressing}
        generating={streaming}
        error={contextError}
        usesExternalRuntime={usesExternalRuntime}
        externalAgentId={runtime.externalAgentId}
        onRefresh={handleRefreshContext}
        onCompress={handleCompressContext}
        onStopCompression={handleStopCompression}
        onClear={usesExternalRuntime ? undefined : handleClearContext}
        lang={lang}
      />
    ),
    [
      conversation?.model,
      conversation?.provider_id,
      conversation?.history_usage,
      storedMessages,
      runtime.externalModel,
      contextCompressing,
      contextError,
      contextLoading,
      contextState,
      displayMessageCount,
      lastDisplayMessageId,
      handleClearContext,
      handleCompressContext,
      handleStopCompression,
      handleRefreshContext,
      providerApiFormats,
      lang,
      streaming,
      runtime.externalAgentId,
      usesExternalRuntime,
    ],
  )

  const knowledgeBaseIds = useMemo(
    () => conversation?.knowledge_base_ids ?? conversation?.knowledgeBaseIds ?? EMPTY_STRINGS,
    [conversation?.knowledge_base_ids, conversation?.knowledgeBaseIds],
  )
  const inputHistory = useMemo(
    () => conversation?.messages
      .filter((message) => message.role === 'user'
        && !isBotSyntheticUserMessage(message.content)
        && !botDirectMessageRef(message.botDirectMessage ?? message.bot_direct_message))
      .map((message) => message.content),
    [conversation?.messages],
  )
  const replyModels = useMemo(
    () => conversation?.reply_models ?? conversation?.replyModels ?? EMPTY_REPLY_MODELS,
    [conversation?.reply_models, conversation?.replyModels],
  )

  return {
    contextCompressing,
    animateClearBoundaryId,
    projectName: projectId ? conversation?.folder ?? boundProject?.name ?? null : null,
    approvalPolicy,
    setApprovalPolicy,
    savingSelection,
    changeModel,
    changeThinkingLevel,
    changeRuntime,
    changeExternalModel,
    changeExternalSandbox,
    persistApprovedExternalSandbox,
    editGoal,
    pauseGoal,
    resumeGoal,
    cancelGoal,
    refreshContextStats,
    compressConversation,
    onSend: send,
    onSendWhileRunning: savingSelection ? undefined : onSendWhileRunning,
    runningSubmitMode,
    canSteerWhileRunning,
    disabled: disabled || savingSelection || contextCompressing,
    onCancel,
    cancelVisible,
    cancelling,
    onOpenSettings: openMainSettings,
    onOpenTools: openMainSettings,
    onCompactContext: handleCompressContext,
    enabledTools,
    toolsDisabledReason,
    toolStatusHint,
    sendDisabledReason: recommendedTools.length > 0 ? toolStatusHint : '',
    agentPlanState: conversation?.agent_plan_state ?? conversation?.agentPlanState ?? null,
    agentTodoState: conversation?.agent_todo_state ?? conversation?.agentTodoState ?? null,
    onAgentPlanModeChange: handleAgentPlanModeChange,
    usesChatRuntime,
    enabledSkills: usesChatRuntime ? [] : slashSkills,
    onOpenSkillSettings: openMainSettings,
    projectId: projectId ?? undefined,
    selectedSet: boundSet,
    onSelectSet: handleSelectSet,
    currentAssistant: botId ? null : currentAssistant,
    onOpenAssistantCenter: botId ? undefined : openMainSettings,
    onSelectAssistant: botId ? undefined : handleSelectAssistant,
    autoFocus: true,
    usesExternalRuntime,
    externalAgentName: runtime.externalAgentId ?? null,
    conversationId,
    botId,
    knowledgeBaseIds,
    inputHistory,
    onLoadInputHistory: isPartialConversation(conversation) ? async () => {
      const targetId = conversationIdRef.current
      if (!targetId) return null
      const complete = await chatApi.getConversation(targetId)
      return conversationIdRef.current === targetId
        ? complete.messages
          .filter(message => message.role === 'user'
            && !isBotSyntheticUserMessage(message.content)
            && !botDirectMessageRef(message.botDirectMessage ?? message.bot_direct_message))
          .map(message => message.content)
        : null
    } : undefined,
    onChangeKnowledgeBaseIds: handleChangeKnowledgeBaseIds,
    forceKnowledgeSearch: conversation?.force_knowledge_search ?? conversation?.forceKnowledgeSearch ?? false,
    onToggleForceKnowledgeSearch: handleToggleForceKnowledgeSearch,
    additionalDirectories: additionalDirectoriesOf(conversation),
    onChangeAdditionalDirectories: handleChangeAdditionalDirectories,
    additionalDirectoryPrimaryRoot: boundProject?.root_path ?? boundProject?.rootPath ?? null,
    mcpServers,
    onToggleMcpServer: handleToggleMcpServer,
    webSearchMode,
    onSetWebSearchMode: handleSetWebSearchMode,
    builtinWebSearchSupported: activeBuiltinWebSearchSupported,
    replyModels,
    onChangeReplyModels: handleChangeReplyModels,
    contextSlot,
    modeOptions: composerModes.options,
    modeValue: composerModes.current,
    onModeChange: handleComposerModeChange,
    presetOptions: composerPresets.options,
    presetValue: composerPresets.current,
    onPresetChange: handleExternalPresetChange,
    presetLocked: Boolean(conversation) && !conversationBlank,
    presetLockedReason: i18n[lang].chatAgentPresetLocked,
  }
}
