import { createChatHistoryReader } from '../chatHistoryReader'
import { DEFAULT_APPROVAL_POLICY } from '../approvalPolicies'
import { mergeConversationMetadata } from '../conversationHistoryWindow'
import { readingWindowAnchor } from '../chatReadingPosition'
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { api } from '../../api/tauri'
import { notifyError } from '../../components/appNoticeStore'
import {
  knownChatConversationRevision,
  recordChatConversationRevision,
  syncChatProtocol,
} from '../../api/chatProtocol'
import { useAsyncQuestionsValue } from '../asyncQuestionsContext'
import { isChatWindowViewing, observeNotificationView } from '../notificationView'
import {
  chatApi,
  normalizeAgentRuntime,
} from '../api'
import { useTauriEvent } from '../hooks/useTauriEvent'
import { useMessageActions } from '../hooks/useMessageActions'
import { useMessageQueue, useRunningSubmitMode, type QueuedMessage } from '../hooks/useMessageQueue'
import { keepNewerTodoState, patchTodoState } from '../subagents/agentTodoState'
import { keepNewerContextMeasurement } from '../contextPanel'
import { findSubagentToolIndex, mergeSubagentProgress, messageToolCalls, userPromptEventToRecord, isStreamTerminal } from '../streamApply'
import { useTurnModelUpdates } from '../hooks/useTurnModelUpdates'
import { createChatExecutionOwner } from '../chatExecutionOwner'
import { createChatSendController } from '../chatSendController'
import { createChatStreamLifecycleOwner, type StreamLifecycleResult } from '../chatStreamLifecycleOwner'
import { createStreamPreviewOwner } from '../streamPreviewOwner'
import { createRunInteractionInbox } from '../runInteractionInbox'
import {
  reset as resetStreamStore,
  setCoarse as setStreamCoarse,
  useStreamCoarse,
} from '../streamingStore'
import type { AssistantStreamStats, MessageListProps } from '../MessageList'
import type {
  AgentPlanState,
  AgentTodoState,
  ContextCompactionResult,
  Conversation,
  GoalState,
  PendingAttachment,
} from '../types'
import { draftKey, updateComposerDraft, type BotDirectReplyQuote } from '../composerDraft'
import { hasActiveComposerForDraft, insertTextIntoComposer, mergeTextIntoComposerDraft } from '../composerInsert'
import { usePopoutComposer } from './usePopoutComposer'
import { usePopoutWorkdir } from './usePopoutWorkdir'
import { useDetectedExternalAgents } from '../composer/permissionModes'
import type { ChatHookPayload } from '../../api/tauri'
import { i18n, type Lang } from '../../components/i18n'

const EMPTY_MESSAGES: Conversation['messages'] = []
const NO_QUEUED_MESSAGES: QueuedMessage[] = []
const NOOP = () => {}
const NOOP_ASYNC = async () => {}

export function usePopoutSession(conversationId: string, lang: Lang) {
  const [conversation, setConversation] = useState<Conversation | null>(null)
  // A queued React update is not yet a visible replacement for the live preview.
  const committedConversationRef = useRef(conversation)
  useLayoutEffect(() => { committedConversationRef.current = conversation }, [conversation])
  const [loadError, setLoadError] = useState('')
  const [historyError, setHistoryError] = useState<string | null>(null)
  const [focusMessageId, setFocusMessageId] = useState<string | null>(null)
  const [hookWarning, setHookWarning] = useState<ChatHookPayload | null>(null)
  const [assistantStreamStatsByMessageId, setAssistantStreamStatsByMessageId] =
    useState<Record<string, AssistantStreamStats>>({})

  const conversationIdRef = useRef(conversationId)
  conversationIdRef.current = conversationId
  const viewActiveRef = useRef(false)
  const incomingReadEpoch = useRef(0)
  const [executionOwner] = useState(createChatExecutionOwner)
  useTurnModelUpdates(executionOwner, setConversation)
  const [previewOwner] = useState(createStreamPreviewOwner)
  const [streamLifecycleOwner] = useState(() => createChatStreamLifecycleOwner(
    executionOwner,
    previewOwner,
    (unknownId) => {
      if (viewActiveRef.current && unknownId === conversationIdRef.current) {
        void syncChatProtocol(unknownId).catch(() => {})
      }
    },
  ))
  const executionRevision = useSyncExternalStore(executionOwner.subscribe, executionOwner.getRevision)
  const [interactionInbox] = useState(() => createRunInteractionInbox({
    confirmTool: api.chatConfirmToolCall,
    respondConsent: api.chatRespondSessionConsent,
  }))
  const interactionSnapshot = useSyncExternalStore(interactionInbox.subscribe, interactionInbox.getSnapshot)
  const cancellingInteractions = executionOwner.isCancellationRequested(conversationId)
  const pendingToolConfirm = cancellingInteractions ? null : interactionSnapshot.toolConfirm
  const pendingSessionConsent = cancellingInteractions ? null : interactionSnapshot.sessionConsent
  const pendingUserPrompt = cancellingInteractions ? null : interactionSnapshot.userPrompt
  const streamCoarse = useStreamCoarse()

  const acceptPersistedConversation = useCallback((next: Conversation) => {
    recordChatConversationRevision(next.id, next.revision)
    setConversation((current) => current?.id === next.id && current.revision > next.revision
      ? current
      : keepNewerContextMeasurement(keepNewerTodoState(next, current), current))
  }, [])

  const applyConversationIfCurrent = useCallback((expectedId: string, next: Conversation) => {
    if (!viewActiveRef.current || conversationIdRef.current !== expectedId) return false
    acceptPersistedConversation(next)
    return true
  }, [acceptPersistedConversation])

  const applyConversationMeta = useCallback((updated: Conversation) => {
    setConversation((current) => (
      current?.id === updated.id && current.revision <= updated.revision
        ? mergeConversationMetadata(current, updated)
        : current
    ))
  }, [])

  const setStreamErrorForConversation = useCallback((targetId: string, message: string) => {
    if (conversationIdRef.current === targetId) {
      setStreamCoarse({ streamError: message })
    }
  }, [])

  const readDisplayWindow = useCallback((id: string) => chatApi.getConversationWindow(
    id, readingWindowAnchor(id, previewOwner.summary(id)?.messageId),
  ), [previewOwner])

  const historyReader = useMemo(() => createChatHistoryReader({
    currentConversation: () => committedConversationRef.current,
    currentConversationId: () => conversationIdRef.current,
    knownConversationRevision: knownChatConversationRevision,
    captureView: () => {
      const epoch = incomingReadEpoch.current
      return () => viewActiveRef.current && incomingReadEpoch.current === epoch
    },
    readWindow: chatApi.getConversationWindow,
    readHistoryPage: chatApi.getConversationPage,
    showHistoryPage: acceptPersistedConversation,
    showHistoryTarget: (next, messageId) => {
      acceptPersistedConversation(next)
      setFocusMessageId(messageId)
    },
    reportHistoryError: (_, error) => setHistoryError(error),
    reportConversationChanged: () => setHistoryError('对话仍在更新，请重试。'),
  }), [acceptPersistedConversation])

  // Bridge hooks that depend on composer context without creating a circular hook order.
  const compressConversationRef = useRef<(id: string) => Promise<ContextCompactionResult>>(
    async () => ({ status: 'failed' }),
  )
  const refreshContextStatsRef = useRef<(id: string) => Promise<void>>(NOOP_ASYNC)
  const sendControllerRef = useRef<ReturnType<typeof createChatSendController> | null>(null)

  const messageQueue = useMessageQueue({
    onCompactContext: (conv) => compressConversationRef.current(conv.id),
    onSendMessage: async (content, attachments, { conversationOverride, botDirectReplyTo }) => {
      const controller = sendControllerRef.current
      if (!controller) return false
      const result = await controller.send({
        content,
        attachments,
        queuedConversation: conversationOverride,
        botDirectReplyTo,
      })
      return result.composerAccepted
    },
    onRestoreToComposer: (message) => {
      const targetId = message.conversationId
      if (targetId && (targetId !== conversationIdRef.current || !hasActiveComposerForDraft(draftKey(targetId)))) {
        mergeTextIntoComposerDraft(
          draftKey(targetId),
          message.content,
          message.attachments,
          message.botDirectReply,
        )
        return
      }
      insertTextIntoComposer(message.content, message.attachments)
      const activeId = targetId ?? conversationIdRef.current
      if (message.botDirectReply && activeId) {
        updateComposerDraft(draftKey(activeId), (draft) => ({ ...draft, botDirectReply: message.botDirectReply }))
      }
    },
    onPendingChange: (id, pending) => {
      void chatApi.setGoalUserQueuePending?.(id, pending)?.catch((err) => {
        console.error('Failed to sync goal user queue pending state:', err)
      })
    },
  })
  const queueCommands = messageQueue.commands

  useEffect(() => {
    incomingReadEpoch.current += 1
    viewActiveRef.current = true
    previewOwner.attach()
    previewOwner.activate(conversationId)
    interactionInbox.activate(conversationId)
    let cancelled = false
    setLoadError('')
    setHistoryError(null)
    setFocusMessageId(null)
    setAssistantStreamStatsByMessageId({})
    void readDisplayWindow(conversationId).then((conv) => {
      if (cancelled) return
      acceptPersistedConversation(conv)
      void syncChatProtocol(conversationId).catch(() => {})
    }).catch((err) => {
      if (cancelled) return
      setLoadError(typeof err === 'string' ? err : (err as Error).message || '加载对话失败')
    })
    return () => {
      cancelled = true
      incomingReadEpoch.current += 1
      viewActiveRef.current = false
      executionOwner.observe({ kind: 'drop', conversationId })
      interactionInbox.observe({ kind: 'drop', conversationId })
      queueCommands.clearConversation(conversationId)
      previewOwner.dispose()
      resetStreamStore()
    }
  }, [acceptPersistedConversation, conversationId, executionOwner, interactionInbox, previewOwner, queueCommands, readDisplayWindow])

  useEffect(() => {
    const hasTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window
    if (!hasTauri || typeof api.chatReportNotificationView !== 'function') return
    const stopObserve = observeNotificationView(api.chatReportNotificationView)
    const syncViewed = () => {
      if (
        isChatWindowViewing()
        && conversationIdRef.current
        && typeof api.chatMarkConversationViewed === 'function'
      ) {
        void api.chatMarkConversationViewed(conversationIdRef.current).catch(() => {})
      }
    }
    syncViewed()
    window.addEventListener('focus', syncViewed)
    document.addEventListener('visibilitychange', syncViewed)
    return () => {
      window.removeEventListener('focus', syncViewed)
      document.removeEventListener('visibilitychange', syncViewed)
      stopObserve()
    }
  }, [conversationId])

  // The preview is replaced only after React commits the authoritative twin.
  useEffect(() => {
    if (conversation) previewOwner.reconcile(conversation.id, conversation.messages)
  }, [conversation, previewOwner])

  const settleExternalRun = useCallback((ready: Extract<StreamLifecycleResult, { kind: 'ready' }>) => {
    const id = ready.terminal.conversationId
    void streamLifecycleOwner.settleExternalTerminal(
      ready.permit,
      () => readDisplayWindow(id),
      (outcome) => {
        if (conversationIdRef.current !== id) return
        if (outcome.kind === 'failed') {
          previewOwner.complete(id, { kind: 'error' })
          setStreamCoarse({ streamError: `回复已结束，但会话回载失败：${outcome.error.message}` })
          void queueCommands.settleAfterRun(id)
          return
        }
        acceptPersistedConversation(outcome.value)
        if (isChatWindowViewing() && typeof api.chatMarkConversationViewed === 'function') {
          void api.chatMarkConversationViewed(id).catch(() => {})
        }
        if (ready.terminal.reason === 'error') {
          previewOwner.complete(id, { kind: 'error' })
          setStreamCoarse({ streamError: '回复生成失败，请稍后重试。' })
          void queueCommands.settleAfterRun(id)
        } else {
          previewOwner.complete(id, { kind: 'persisted', committedMessages: committedConversationRef.current?.messages ?? EMPTY_MESSAGES })
          void queueCommands.settleAfterRun(id, outcome.value)
        }
      },
    )
  }, [acceptPersistedConversation, previewOwner, queueCommands, readDisplayWindow, streamLifecycleOwner])

  useTauriEvent(api.onChatStream, (payload) => {
    if (payload.conversationId !== conversationIdRef.current) return
    const result = streamLifecycleOwner.receive(payload)
    if (isStreamTerminal(payload)) {
      interactionInbox.observe({ kind: 'runTerminal', conversationId: payload.conversationId, runId: payload.runId })
    }
    if (result.kind === 'started') {
      setHookWarning(null)
      interactionInbox.observe({ kind: 'runStarted', conversationId: payload.conversationId, runId: payload.runId })
      if (payload.snapshotPendingInteractions) {
        interactionInbox.reconcileRun(payload.conversationId, payload.runId, payload.snapshotPendingInteractions)
      }
      if (
        result.external
        && typeof payload.baseRevision === 'number'
        && payload.baseRevision > (committedConversationRef.current?.revision ?? 0)
      ) {
        const id = payload.conversationId
        const epoch = incomingReadEpoch.current
        void readDisplayWindow(id).then((updated) => {
          if (
            updated
            && epoch === incomingReadEpoch.current
            && id === conversationIdRef.current
            && viewActiveRef.current
          ) {
            acceptPersistedConversation(updated)
          }
        }).catch((error) => console.error('Failed to reload external user prompt in popout:', error))
      }
    } else if (result.kind === 'ready') {
      previewOwner.freeze(payload.conversationId)
      settleExternalRun(result)
    }
  })

  useTauriEvent(api.onChatTool, (payload) => {
    if (payload.conversationId !== conversationIdRef.current
      || !executionOwner.snapshot(payload.conversationId).inFlight
      || !executionOwner.allowsStreamPayload(payload)) return
    if (!executionOwner.observe({
      kind: 'runEvent', conversationId: payload.conversationId, runId: payload.runId,
    })) return
    const result = previewOwner.projectDisplay({ kind: 'tool', payload })
    if (result.accepted && result.confirmedQueueMessageId) {
      queueCommands.confirm(payload.conversationId, result.confirmedQueueMessageId)
    }
  })

  useTauriEvent(api.onChatSubagent, (payload) => {
    const id = payload.parentConversationId
    if (id !== conversationIdRef.current) return
    const inFlight = executionOwner.snapshot(id).inFlight
    const preview = previewOwner.summary(id)
    if (inFlight && preview
      && (payload.parentRunId
        ? preview.runId === payload.parentRunId
        : Boolean(payload.parentToolCallId && preview.toolCalls.some((tool) => tool.id === payload.parentToolCallId)))
      && executionOwner.allowsStreamPayload({ conversationId: id, runId: payload.parentRunId })
      && executionOwner.observe({ kind: 'runEvent', conversationId: id, runId: payload.parentRunId })
      && previewOwner.projectDisplay({ kind: 'subagent', payload }).accepted) return
    setConversation((current) => {
      if (!current || current.id !== id || conversationIdRef.current !== id) return current
      let changed = false
      const messages = current.messages.map((message) => {
        const tools = messageToolCalls(message)
        const index = payload.parentToolCallId && payload.externalSessionId === undefined
          ? tools.findIndex((tool) => tool.id === payload.parentToolCallId)
          : inFlight ? -1 : findSubagentToolIndex(tools, payload)
        if (index < 0) return message
        changed = true
        const nextTools = tools.map((tool, i) => i === index ? mergeSubagentProgress(tool, payload) : tool)
        return { ...message, toolCalls: nextTools, tool_calls: nextTools }
      })
      return changed ? { ...current, messages } : current
    })
  })

  useTauriEvent(api.onChatToolConfirm, (payload) => {
    if (payload.conversationId !== conversationIdRef.current
      || !executionOwner.snapshot(payload.conversationId).inFlight
      || !executionOwner.observe({ kind: 'runEvent', conversationId: payload.conversationId, runId: payload.runId })) return
    interactionInbox.observe({ kind: 'toolRequested', payload })
  })

  useTauriEvent(api.onChatToolConfirmWithdraw, (payload) => {
    if (payload.conversationId !== conversationIdRef.current) return
    interactionInbox.observe({ kind: 'toolWithdrawn', ...payload })
  })

  useTauriEvent(api.onChatSessionConsent, (payload) => {
    if (payload.conversationId !== conversationIdRef.current
      || !executionOwner.snapshot(payload.conversationId).inFlight
      || !executionOwner.observe({ kind: 'runEvent', conversationId: payload.conversationId, runId: payload.runId })) return
    interactionInbox.observe({ kind: 'consentRequested', payload })
  })

  useTauriEvent(api.onChatSessionConsentResolved, (payload) => {
    if (payload.conversationId !== conversationIdRef.current) return
    interactionInbox.observe({ kind: 'consentResolved', ...payload })
  })

  useTauriEvent(api.onChatProtocolIssue, ({ issue, conversationId: id, missingRunIds }) => {
    if (issue !== 'resync_required' || !id || id !== conversationIdRef.current) return
    if (missingRunIds?.length) {
      for (const runId of missingRunIds) {
        interactionInbox.observe({ kind: 'runTerminal', conversationId: id, runId })
      }
      const nowIdle = executionOwner.retireMissingRuns(id, missingRunIds)
      if (nowIdle) {
        previewOwner.complete(id, {
          kind: 'persisted',
          committedMessages: committedConversationRef.current?.messages ?? EMPTY_MESSAGES,
        })
      }
    }
    void readDisplayWindow(id).then((updated) => {
      if (id === conversationIdRef.current && viewActiveRef.current) acceptPersistedConversation(updated)
    }).catch((error) => console.error('Failed to reload popout conversation after protocol resync:', error))
  })

  useTauriEvent(api.onChatProtocolReset, () => {
    const id = conversationIdRef.current
    if (!viewActiveRef.current || !id) return
    void syncChatProtocol(id).catch(() => {})
  })

  useTauriEvent(api.onChatUserPrompt, (payload) => {
    if (payload.conversationId !== conversationIdRef.current
      || !executionOwner.snapshot(payload.conversationId).inFlight
      || !executionOwner.observe({ kind: 'runEvent', conversationId: payload.conversationId, runId: payload.runId })) return
    if (executionOwner.allowsStreamPayload(payload)) {
      previewOwner.projectDisplay({ kind: 'userPrompt', payload })
    }
    interactionInbox.observe({ kind: 'userPromptRequested', payload })
  })

  useTauriEvent(api.onChatUserPromptResolved, (payload) => {
    if (payload.conversationId !== conversationIdRef.current) return
    interactionInbox.observe({ kind: 'userAnswered', ...payload })
  })

  useTauriEvent(api.onChatHook, (payload) => {
    if (payload.conversationId !== conversationIdRef.current) return
    setHookWarning(payload)
  })

  useTauriEvent(api.onChatQueuedTextsRestored, (payload) => {
    if (payload.conversationId !== conversationIdRef.current) return
    queueCommands.restoreClearedQueue(payload.conversationId, payload.texts)
  })

  useTauriEvent(api.onChatStatusNote, (payload) => {
    if (payload.conversationId !== conversationIdRef.current
      || !executionOwner.snapshot(payload.conversationId).inFlight
      || !executionOwner.allowsStreamPayload(payload)) return
    if (!executionOwner.observe({
      kind: 'runEvent', conversationId: payload.conversationId, runId: payload.runId,
    })) return
    previewOwner.projectDisplay({ kind: 'status', payload })
  })

  useTauriEvent(api.onChatTodo, (payload) => {
    if (payload.conversationId !== conversationIdRef.current) return
    const todoState = payload.todoState as AgentTodoState
    setConversation((current) => current
      ? patchTodoState(current, todoState, payload.revision)
      : current)
  })

  useTauriEvent(api.onChatPlan, (payload) => {
    if (payload.conversationId !== conversationIdRef.current) return
    const planState = payload.planState as AgentPlanState
    setConversation((current) => current
      ? { ...current, agent_plan_state: planState, agentPlanState: planState }
      : current)
  })

  useTauriEvent(api.onChatGoal, (payload) => {
    if (payload.conversationId !== conversationIdRef.current) return
    const goal = payload.goalState as GoalState | null
    setConversation((current) => current
      ? { ...current, goal_state: goal ?? undefined, goalState: goal ?? undefined }
      : current)
  })

  useTauriEvent(api.onChatTitle, ({ conversationId: id }) => {
    if (id !== conversationIdRef.current) return
    void readDisplayWindow(id).then((updated) => {
      if (id === conversationIdRef.current && viewActiveRef.current) acceptPersistedConversation(updated)
    }).catch((error) => console.error('Failed to refresh generated title:', error))
  })

  const refreshAgentMessages = useCallback((id: string) => {
    if (id !== conversationIdRef.current) return
    const epoch = incomingReadEpoch.current
    void readDisplayWindow(id).then(updated => {
      if (epoch === incomingReadEpoch.current && id === conversationIdRef.current && viewActiveRef.current) acceptPersistedConversation(updated)
    }).catch(error => console.error('Failed to refresh agent messages:', error))
  }, [acceptPersistedConversation, readDisplayWindow])

  useTauriEvent(api.onChatSubagentIrc, message => {
    if (!message.observation) refreshAgentMessages(message.conversationId)
  })
  useTauriEvent(api.onChatSubagentActivity, refreshAgentMessages)
  useTauriEvent(
    api.onChatConversationUpdated ?? (() => Promise.resolve(NOOP)),
    ({ conversationId: id, revision }) => {
      if (id !== conversationIdRef.current || executionOwner.snapshot(id).inFlight) return
      if ((committedConversationRef.current?.revision ?? 0) < revision) {
        refreshAgentMessages(id)
      }
    },
  )

  const settlementPorts = useMemo<Parameters<typeof executionOwner.finish>[2]>(() => ({
    completeWithConversation: (id, persisted) => {
      if (conversationIdRef.current !== id) return
      interactionInbox.observe({ kind: 'drop', conversationId: id })
      acceptPersistedConversation(persisted)
      previewOwner.complete(id, { kind: 'persisted', committedMessages: committedConversationRef.current?.messages ?? EMPTY_MESSAGES })
    },
    completeTerminal: async (terminal) => {
      const id = terminal.conversationId
      try {
        const persisted = await readDisplayWindow(id)
        if (conversationIdRef.current !== id) return
        acceptPersistedConversation(persisted)
        if (terminal.reason === 'error') {
          previewOwner.complete(id, { kind: 'error' })
          setStreamCoarse({ streamError: '回复生成失败，请稍后重试。' })
        } else {
          previewOwner.complete(id, { kind: 'persisted', committedMessages: committedConversationRef.current?.messages ?? EMPTY_MESSAGES })
        }
      } catch (error) {
        if (conversationIdRef.current !== id) return
        previewOwner.complete(id, { kind: 'error' })
        setStreamCoarse({
          streamError: `回复已结束，但会话回载失败：${error instanceof Error ? error.message : String(error)}`,
        })
      }
    },
    abandonPreview: (id) => previewOwner.complete(id, { kind: 'error' }),
    settleQueue: (id, persisted) => {
      void queueCommands.settleAfterRun(id, persisted)
    },
  }), [acceptPersistedConversation, interactionInbox, previewOwner, queueCommands, readDisplayWindow])

  const sendController = useMemo(() => createChatSendController({
    executionOwner,
    previewOwner,
    persistence: chatApi,
    settlementPorts,
    presentation: {
      currentConversationId: () => conversationIdRef.current,
      present: (event) => {
        if (event.kind === 'started') {
          setHookWarning(null)
          setStreamCoarse({ streamError: '' })
          return
        }
        if (event.kind === 'updated') {
          if (viewActiveRef.current && conversationIdRef.current === event.conversation.id) {
            acceptPersistedConversation(event.conversation)
          }
          return
        }
        if (event.kind === 'outcome') {
          if (!viewActiveRef.current || conversationIdRef.current !== event.conversationId) return
          if (event.outcome.kind === 'persisted' || event.outcome.kind === 'persisted_error') {
            acceptPersistedConversation(event.outcome.conversation)
          }
          if (event.outcome.kind !== 'persisted') {
            setStreamCoarse({ streamError: event.outcome.error.message })
          }
        }
      },
    },
  }), [acceptPersistedConversation, executionOwner, previewOwner, settlementPorts])
  sendControllerRef.current = sendController

  const handleSend = useCallback(async (
    content: string,
    attachments: PendingAttachment[] = [],
    options?: { onAccepted?: () => void; attachmentSkillId?: string | null; botDirectReplyTo?: string },
  ) => {
    const conv = committedConversationRef.current
    if (!conv || conv.id !== conversationId) return false
    const result = await sendController.send({
      content,
      attachments,
      botDirectReplyTo: options?.botDirectReplyTo,
      preparation: {
        conversation: conv,
        override: true,
        forceNew: false,
        providerId: conv.provider_id,
        model: conv.model,
        projectName: null,
        projectId: conv.project_id ?? conv.projectId ?? null,
        setId: conv.set_id ?? conv.setId ?? null,
        draft: {
          agentRuntime: normalizeAgentRuntime(conv),
          knowledgeBaseIds: [],
          forceKnowledgeSearch: false,
          additionalDirectories: [],
          thinkingLevel: null,
          webSearchMode: null,
          rememberedWebSearchMode: undefined,
          replyModels: [],
        },
        providerOAuthTypes: {},
      },
      attachmentSkillId: options && 'attachmentSkillId' in options
        ? options.attachmentSkillId ?? null
        : conv.active_skill_id ?? conv.activeSkillId ?? null,
      disabledReason: '',
      onAccepted: options?.onAccepted,
    })
    return result.composerAccepted
  }, [conversationId, sendController])

  const handleCancel = useCallback(async () => {
    if (!executionOwner.snapshot(conversationId).inFlight) return
    const result = await streamLifecycleOwner.cancelRun(
      conversationId,
      () => chatApi.cancelStream(conversationId),
    )
    if (result.kind === 'failed') {
      console.error('Failed to cancel stream:', result.error)
      setStreamCoarse({ streamError: result.error.message })
    }
    if (result.kind !== 'ignored' && result.kind !== 'superseded') setStreamCoarse({ cancelling: false })
  }, [conversationId, executionOwner, streamLifecycleOwner])

  const resolvePendingToolConfirm = useCallback((
    interactionId: string,
    approved: boolean,
    always = false,
    permissionMode: string | null = null,
  ) => interactionInbox.respondTool({ interactionId, approved, always, permissionMode }), [interactionInbox])

  const resolveToolConfirm = useCallback((
    approved: boolean,
    always = false,
    permissionMode: string | null = null,
  ) => pendingToolConfirm
    ? resolvePendingToolConfirm(pendingToolConfirm.interactionId, approved, always, permissionMode)
    : Promise.resolve(false), [pendingToolConfirm, resolvePendingToolConfirm])

  const resolveSessionConsent = useCallback((granted: boolean) => interactionInbox.respondConsent(granted), [interactionInbox])

  const dismissPendingUserPrompt = useCallback((convId: string, runId: string, interactionId: string) => {
    interactionInbox.observe({ kind: 'userAnswered', conversationId: convId, runId, interactionId })
  }, [interactionInbox])

  const pendingUserPromptRecord = pendingUserPrompt ? userPromptEventToRecord(pendingUserPrompt) : null
  const runtime = normalizeAgentRuntime(conversation)
  const usesChatRuntime = runtime.kind === 'chat'
  const usesExternalRuntime = runtime.kind === 'external'
  const detectedExternalAgents = useDetectedExternalAgents(conversationId)
  const externalAgent = detectedExternalAgents.find((agent) => agent.id === runtime.externalAgentId)

  const storedMessages = conversation?.messages ?? EMPTY_MESSAGES
  const displayMessages = useMemo(() => {
    void executionRevision
    return executionOwner.overlayMessages(conversation?.id, storedMessages)
  }, [conversation?.id, executionOwner, executionRevision, storedMessages])

  const popoutForkNavigation = useMemo(() => ({
    beginConversationCreation: () => ({
      navigation: { id: 0 } as never,
      startingConversationId: conversationIdRef.current,
      startingPath: '',
      draft: '',
    }),
    isConversationCreationCurrent: () => viewActiveRef.current,
    commitCreatedConversation: (_permit: unknown, forked: Conversation) => {
      void chatApi.openConversationPopout(forked.id).catch((err) => notifyError(String(err)))
      return true
    },
  }), [])

  const messageActions = useMessageActions({
    currentConversationRef: committedConversationRef,
    navigation: popoutForkNavigation,
    applyConversationIfCurrent,
    applyConversationMeta,
    setStreamErrorForConversation,
    setAssistantStreamStatsByMessageId,
    refreshSidebar: NOOP,
    refreshContextStats: (id) => refreshContextStatsRef.current(id),
    lang,
  })

  const handleSwitchBranch = useCallback(async (branchId: string): Promise<boolean> => {
    if (executionOwner.snapshot(conversationId).inFlight) return false
    return messageActions.switchBranch(branchId)
  }, [conversationId, executionOwner, messageActions])

  const workdir = usePopoutWorkdir(
    conversationId,
    conversation?.project_id ?? conversation?.projectId ?? null,
    `${runtime.kind}:${runtime.externalAgentId ?? ''}`,
    conversation?.worktree?.path,
  )

  const currentQueuedMessages = messageQueue.queued[conversationId] ?? NO_QUEUED_MESSAGES
  const runningSubmitMode = useRunningSubmitMode()
  const activeReplyModels = conversation?.reply_models ?? conversation?.replyModels ?? []
  const canSteerCurrentConversation =
    (!usesExternalRuntime || externalAgent?.capabilities.steering === 'native')
    && activeReplyModels.length < 2
  const currentInFlight = executionOwner.snapshot(conversationId).inFlight

  const handleSendWhileRunning = useCallback((
    content: string,
    attachments: PendingAttachment[],
    botDirectReply?: BotDirectReplyQuote,
    mode?: 'queue' | 'steer',
  ) => {
    const conv = committedConversationRef.current
    if (conv) {
      queueCommands.sendWhileRunning(conv, content, attachments, botDirectReply, {
        mode: mode ?? 'queue',
        canSteer: canSteerCurrentConversation,
      })
    }
  }, [canSteerCurrentConversation, queueCommands])

  const handleInsertQueuedMessage = useCallback(async (messageId: string) => {
    const conv = committedConversationRef.current
    if (!conv) return
    if (!executionOwner.snapshot(conv.id).inFlight && !previewOwner.isStreaming(conv.id)) {
      await queueCommands.drain(conv, messageId)
    } else if (canSteerCurrentConversation) {
      await queueCommands.steer(conv.id, messageId)
    }
  }, [canSteerCurrentConversation, executionOwner, previewOwner, queueCommands])

  const handleRemoveQueuedMessage = useCallback((messageId: string) => {
    queueCommands.remove(conversationId, messageId)
  }, [conversationId, queueCommands])

  const handleRestoreQueuedMessage = useCallback((messageId: string) => {
    queueCommands.restoreToComposer(conversationId, messageId)
  }, [conversationId, queueCommands])

  const handleSendInteractivePrompt = useCallback((prompt: string) => {
    const trimmed = prompt.trim()
    const conv = committedConversationRef.current
    if (!trimmed || !conv) return
    if (executionOwner.snapshot(conv.id).inFlight) {
      handleSendWhileRunning(trimmed, [])
      return
    }
    void handleSend(trimmed, [])
  }, [executionOwner, handleSend, handleSendWhileRunning])

  const {
    contextCompressing = false,
    animateClearBoundaryId = null,
    projectName = null,
    approvalPolicy = DEFAULT_APPROVAL_POLICY,
    setApprovalPolicy = NOOP_ASYNC,
    savingSelection = false,
    changeModel = NOOP_ASYNC,
    changeThinkingLevel = NOOP_ASYNC,
    changeRuntime = NOOP_ASYNC,
    changeExternalModel = NOOP_ASYNC,
    changeExternalSandbox = NOOP_ASYNC,
    persistApprovedExternalSandbox = NOOP_ASYNC,
    editGoal = NOOP_ASYNC,
    pauseGoal = NOOP_ASYNC,
    resumeGoal = NOOP_ASYNC,
    cancelGoal = NOOP_ASYNC,
    refreshContextStats,
    compressConversation,
    ...inputBarProps
  } = usePopoutComposer({
    conversation,
    setConversation,
    conversationId,
    lang,
    displayMessages,
    streaming: streamCoarse.streaming,
    usesChatRuntime,
    usesExternalRuntime,
    runtime,
    detectedExternalAgents,
    onSend: handleSend,
    onSendWhileRunning: handleSendWhileRunning,
    runningSubmitMode,
    canSteerWhileRunning: canSteerCurrentConversation,
    onCancel: handleCancel,
    cancelVisible: streamCoarse.streaming || (currentInFlight && !cancellingInteractions),
    cancelling: streamCoarse.cancelling,
    disabled: streamCoarse.streaming || currentInFlight,
  })

  const enqueueAsyncQuestionReply = useCallback((targetConv: Conversation, text: string) => {
    const queued = queueCommands.enqueue(targetConv.id, text, [])
    if (!queued) throw new Error('答复未能发送，请重试')
    void queueCommands.drain(targetConv)
  }, [queueCommands])
  const isPopoutTargetRunning = useCallback(
    (id: string) => executionOwner.snapshot(id).inFlight,
    [executionOwner],
  )
  const getCommittedConversation = useCallback(() => committedConversationRef.current, [])
  const asyncQuestionsValue = useAsyncQuestionsValue({
    conversationId,
    messages: conversation?.messages,
    getConversation: getCommittedConversation,
    isRunning: isPopoutTargetRunning,
    sendWhileRunning: handleSendWhileRunning,
    enqueueAndDrain: enqueueAsyncQuestionReply,
  })

  if (compressConversation) compressConversationRef.current = compressConversation
  if (refreshContextStats) refreshContextStatsRef.current = refreshContextStats

  const messageListProps: MessageListProps = {
    conversationId,
    botId: conversation?.bot_id ?? conversation?.botId ?? null,
    externalAgentId: runtime.kind === 'external' ? runtime.externalAgentId ?? undefined : undefined,
    compactionInProgress: contextCompressing,
    animateClearBoundaryId,
    contextState: conversation?.context_state ?? conversation?.contextState,
    agentHandoffs: conversation?.agent_handoffs,
    externalHistory: conversation?.external_history,
    forkOrigin: conversation?.forked_from ?? conversation?.forkedFrom,
    onOpenConversation: id => { void chatApi.openConversationPopout(id).catch(error => notifyError(String(error))) },
    messages: displayMessages,
    assistantStreamStatsByMessageId,
    historyStart: conversation?.history_start,
    historyGap: conversation?.history_gap,
    historyDirectory: conversation?.history_directory,
    historyTurnCount: conversation?.history_turn_count,
    historyRevision: conversation?.revision,
    historyArtifacts: conversation?.history_artifacts,
    onLoadHistory: historyReader.loadHistoryPage,
    onFocusHistoryMessage: historyReader.focusHistoryMessage,
    historyLoadError: historyError,
    focusMessageId,
    onFocusMessageHandled: () => setFocusMessageId(null),
    lang,
    sessionProviderId: conversation?.provider_id,
    sessionModel: conversation?.model,
    groupSelections: conversation?.group_selections ?? conversation?.groupSelections,
    onSetGroupSelection: messageActions.setGroupSelection,
    onUpdateMessage: messageActions.updateMessage,
    onDeleteMessage: messageActions.deleteMessage,
    messageDeleteLabel: usesExternalRuntime ? i18n[lang].dialogDelete : i18n[lang].chatMessageRemoveFromBranch,
    onRewindMessage: messageActions.rewindToMessage,
    onForkMessage: messageActions.forkAtMessage,
    onSaveMessageToNote: messageActions.saveMessageToNote,
    onSendPrompt: handleSendInteractivePrompt,
    pendingInjections: currentQueuedMessages,
    canInsertQueuedMessage: canSteerCurrentConversation || !currentInFlight,
    onInsertQueuedMessage: handleInsertQueuedMessage,
    onRemoveQueuedMessage: handleRemoveQueuedMessage,
    onRestoreQueuedMessage: handleRestoreQueuedMessage,
  }

  return {
    conversation,
    loadError,
    runtime,
    externalAgent,
    usesChatRuntime,
    usesExternalRuntime,
    approvalPolicy,
    savingSelection,
    workdir,
    inputBarProps,
    projectName,
    messageListProps,
    streamError: streamCoarse.streamError,
    interactionSnapshot,
    cancellingInteractions,
    pendingToolConfirm,
    pendingSessionConsent,
    pendingUserPrompt,
    pendingUserPromptRecord,
    userPromptDraft: interactionSnapshot.userPromptDraft,
    toolConfirmError: interactionSnapshot.toolConfirmError,
    sessionConsentError: interactionSnapshot.sessionConsentError,
    toolConfirmSubmitting: interactionSnapshot.toolConfirmSubmitting,
    sessionConsentSubmitting: interactionSnapshot.sessionConsentSubmitting,
    resolvePendingToolConfirm,
    resolveToolConfirm,
    resolveSessionConsent,
    dismissPendingUserPrompt,
    dismissUserPrompt: () => {
      if (pendingUserPrompt) interactionInbox.observe({ kind: 'userAnswered', ...pendingUserPrompt })
    },
    persistApprovedExternalSandbox,
    hookWarning,
    dismissHookWarning: () => setHookWarning(null),
    handleModelChange: changeModel,
    handleThinkingLevelChange: changeThinkingLevel,
    handleRuntimeChange: changeRuntime,
    handleExternalModelChange: changeExternalModel,
    handleApprovalPolicyChange: setApprovalPolicy,
    handleSandboxChange: changeExternalSandbox,
    handleSwitchBranch,
    editGoal,
    pauseGoal,
    resumeGoal,
    cancelGoal,
    asyncQuestionsValue,
  }
}
