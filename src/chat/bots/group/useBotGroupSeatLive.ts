import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { subscribeChatProtocol, syncChatProtocol } from '../../../api/chatProtocol'
import { api, isTauriRuntime, type AskUserPromptPayload } from '../../../api/tauri'
import type { BotGroupMemberSeat, BotSummary } from '../../../api/botContracts'
import type { ChatToolPayload } from '../../../generated/chatProtocol'
import { chatApi } from '../../api'
import {
  createRunInteractionInbox,
  type ConversationWaitKind,
  type RunInteractionSnapshot,
} from '../../runInteractionInbox'
import type { AgentRuntimeConfig } from '../../types'

export interface BotGroupSeatLiveProjection {
  runId: string | null
  running: boolean
  text: string
  reasoning: string
  tools: ChatToolPayload[]
  activeToolName: string | null
  statusNote: string | null
}

export interface WaitingGroupSeat {
  botId: string
  botName: string
  conversationId: string
  kind: ConversationWaitKind
  runtime: AgentRuntimeConfig
}

const DEFAULT_BUILTIN_RUNTIME: AgentRuntimeConfig = { kind: 'builtin' }

export function useBotGroupSeatLive(
  seats: readonly BotGroupMemberSeat[],
  botById: ReadonlyMap<string, BotSummary>,
): {
  liveByConversationId: ReadonlyMap<string, BotGroupSeatLiveProjection>
  waitingSeats: readonly WaitingGroupSeat[]
  selectedWaitingSeat: WaitingGroupSeat | null
  setSelectedWaitingConversationId: (conversationId: string) => void
  interactionSnapshot: RunInteractionSnapshot
  resolveToolConfirm: (
    interactionId: string,
    approved: boolean,
    always?: boolean,
    permissionMode?: string | null,
  ) => Promise<boolean>
  resolveSessionConsent: (granted: boolean) => Promise<boolean>
  dismissUserPrompt: (conversationId: string, runId: string, interactionId: string) => void
  persistApprovedSandbox: (
    conversationId: string,
    runtime: AgentRuntimeConfig,
    sandbox: string,
  ) => Promise<void>
} {
  const [liveMap, setLiveMap] = useState<Map<string, BotGroupSeatLiveProjection>>(() => new Map())
  const [selectedWaitingConvId, setSelectedWaitingConvId] = useState<string | null>(null)
  const seatIdsKey = useMemo(() => seats.map((s) => s.conversationId).sort().join(','), [seats])
  const seatConvIdSet = useMemo(() => new Set(seats.map((s) => s.conversationId)), [seats])
  const seatSetRef = useRef(seatConvIdSet)
  seatSetRef.current = seatConvIdSet

  const [interactionInbox] = useState(() =>
    createRunInteractionInbox({
      confirmTool: api.chatConfirmToolCall,
      respondConsent: api.chatRespondSessionConsent,
    }),
  )

  const interactionSnapshot = useSyncExternalStore(
    interactionInbox.subscribe,
    interactionInbox.getSnapshot,
    interactionInbox.getSnapshot,
  )

  // Subscribe to live + snapshot chat protocol events for active room seats
  useEffect(() => {
    if (!isTauriRuntime() || seatConvIdSet.size === 0) return
    let disposed = false
    let cleanup: (() => void) | undefined

    void subscribeChatProtocol((event) => {
      if (disposed || event.scope !== 'run') return
      if (!seatSetRef.current.has(event.conversationId)) return
      const convId = event.conversationId

      // 1. Feed run interaction inbox (tool confirm / session consent / ask_question)
      if (event.type === 'run_started') {
        interactionInbox.observe({ kind: 'runStarted', conversationId: convId, runId: event.runId })
      } else if (
        event.type === 'run_completed'
        || event.type === 'run_failed'
        || event.type === 'run_cancelled'
      ) {
        interactionInbox.observe({ kind: 'runTerminal', conversationId: convId, runId: event.runId })
      } else if (event.type === 'stream_attempt_discarded') {
        interactionInbox.observe({
          kind: 'attemptDiscarded',
          conversationId: convId,
          runId: event.runId,
          toolIds: event.toolIds,
        })
      } else if (event.type === 'tool_approval_requested') {
        interactionInbox.observe({
          kind: 'toolRequested',
          payload: {
            conversationId: convId,
            runId: event.runId,
            messageId: event.messageId,
            interactionId: event.interactionId,
            toolCallId: event.toolCallId,
            name: event.name,
            source: event.source,
            serverId: event.serverId,
            target: event.target,
            argumentsPreview: event.argumentsPreview,
            sensitivity: event.sensitivity,
          },
        })
      } else if (event.type === 'tool_approval_withdrawn') {
        interactionInbox.observe({
          kind: 'toolWithdrawn',
          conversationId: convId,
          interactionId: event.interactionId,
        })
      } else if (event.type === 'session_consent_requested') {
        interactionInbox.observe({
          kind: 'consentRequested',
          payload: {
            conversationId: convId,
            runId: event.runId,
            messageId: event.messageId,
          },
        })
      } else if (event.type === 'session_consent_resolved') {
        interactionInbox.observe({
          kind: 'consentResolved',
          conversationId: convId,
          runId: event.runId,
        })
      } else if (event.type === 'user_prompt_requested') {
        interactionInbox.observe({
          kind: 'userPromptRequested',
          payload: {
            conversationId: convId,
            runId: event.runId,
            messageId: event.messageId,
            interactionId: event.interactionId,
            toolCallId: event.toolCallId,
            id: event.toolCallId,
            name: event.name,
            source: event.source,
            prompt: event.prompt as AskUserPromptPayload,
            structuredContent: event.structuredContent,
          },
        })
      } else if (event.type === 'user_prompt_resolved') {
        interactionInbox.observe({
          kind: 'userAnswered',
          conversationId: convId,
          runId: event.runId,
          interactionId: event.interactionId,
        })
      }

      // 2. Project live streaming text, reasoning, and tool indicators
      setLiveMap((prev) => {
        const cur = prev.get(convId) ?? {
          runId: event.runId,
          running: true,
          text: '',
          reasoning: '',
          tools: [],
          activeToolName: null,
          statusNote: null,
        }
        let next: BotGroupSeatLiveProjection | null = null

        if (event.type === 'run_started') {
          next = {
            runId: event.runId,
            running: true,
            text: '',
            reasoning: '',
            tools: [],
            activeToolName: null,
            statusNote: null,
          }
        } else if (event.type === 'text_delta') {
          next = {
            ...cur,
            runId: event.runId,
            running: true,
            text: cur.text + event.delta,
          }
        } else if (event.type === 'text_segment_replaced') {
          next = {
            ...cur,
            runId: event.runId,
            running: true,
            text: event.content || event.text,
          }
        } else if (event.type === 'reasoning_delta') {
          next = {
            ...cur,
            runId: event.runId,
            running: true,
            reasoning: cur.reasoning + event.delta,
          }
        } else if (event.type === 'stream_attempt_discarded') {
          next = {
            ...cur,
            text: '',
            reasoning: '',
          }
        } else if (event.type === 'tool_updated') {
          const filtered = cur.tools.filter((t) => t.id !== event.tool.id)
          const tools = [...filtered, event.tool]
          const runningTool = [...tools]
            .reverse()
            .find((t) => t.status === 'running' || t.status === 'pending')
          next = {
            ...cur,
            runId: event.runId,
            running: true,
            tools,
            activeToolName: runningTool?.name ?? null,
          }
        } else if (event.type === 'status_note_updated') {
          next = {
            ...cur,
            statusNote: event.note,
          }
        } else if (
          event.type === 'run_completed'
          || event.type === 'run_failed'
          || event.type === 'run_cancelled'
        ) {
          next = {
            ...cur,
            runId: event.runId,
            running: false,
            text: event.full || cur.text,
            activeToolName: null,
            statusNote: null,
          }
        }

        if (!next) return prev
        const copy = new Map(prev)
        copy.set(convId, next)
        return copy
      })
    })
      .then((unsub) => {
        if (disposed) unsub()
        else cleanup = unsub
      })
      .catch(() => {})

    // Sync protocol state for all active seats so already-running turns and pending approvals hydrate immediately
    for (const convId of seatConvIdSet) {
      void syncChatProtocol(convId).catch(() => {})
    }

    return () => {
      disposed = true
      cleanup?.()
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [interactionInbox, seatIdsKey])

  const waitingSeats = useMemo<WaitingGroupSeat[]>(() => {
    const out: WaitingGroupSeat[] = []
    for (const seat of seats) {
      const kind = interactionSnapshot.waitingConversations.get(seat.conversationId)
      if (!kind) continue
      const bot = botById.get(seat.botId)
      out.push({
        botId: seat.botId,
        botName: bot?.name ?? seat.botId,
        conversationId: seat.conversationId,
        kind,
        runtime: bot?.runtime.agentRuntime ?? DEFAULT_BUILTIN_RUNTIME,
      })
    }
    return out
  }, [botById, interactionSnapshot.waitingConversations, seats])

  const selectedWaitingSeat = useMemo<WaitingGroupSeat | null>(() => {
    if (waitingSeats.length === 0) return null
    return (
      waitingSeats.find((s) => s.conversationId === selectedWaitingConvId) ?? waitingSeats[0]
    )
  }, [selectedWaitingConvId, waitingSeats])

  useEffect(() => {
    interactionInbox.activate(selectedWaitingSeat?.conversationId ?? null)
  }, [interactionInbox, selectedWaitingSeat?.conversationId])

  const resolveToolConfirm = useCallback(
    (
      interactionId: string,
      approved: boolean,
      always = false,
      permissionMode: string | null = null,
    ) =>
      interactionInbox.respondTool({
        interactionId,
        approved,
        always,
        permissionMode,
      }),
    [interactionInbox],
  )

  const resolveSessionConsent = useCallback(
    (granted: boolean) => interactionInbox.respondConsent(granted),
    [interactionInbox],
  )

  const dismissUserPrompt = useCallback(
    (conversationId: string, runId: string, interactionId: string) => {
      interactionInbox.observe({
        kind: 'userAnswered',
        conversationId,
        runId,
        interactionId,
      })
    },
    [interactionInbox],
  )

  const persistApprovedSandbox = useCallback(
    async (conversationId: string, runtime: AgentRuntimeConfig, sandbox: string) => {
      try {
        await chatApi.setAgentRuntime(conversationId, {
          ...runtime,
          kind: 'external',
          externalSandbox: sandbox,
        })
      } catch (err) {
        console.error('Failed to persist group seat sandbox mode:', err)
      }
    },
    [],
  )

  return {
    liveByConversationId: liveMap,
    waitingSeats,
    selectedWaitingSeat,
    setSelectedWaitingConversationId: setSelectedWaitingConvId,
    interactionSnapshot,
    resolveToolConfirm,
    resolveSessionConsent,
    dismissUserPrompt,
    persistApprovedSandbox,
  }
}
