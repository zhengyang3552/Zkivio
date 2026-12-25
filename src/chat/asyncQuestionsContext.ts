import { createContext, useMemo, useState, type Dispatch, type SetStateAction } from 'react'
import type { Conversation, PendingAttachment } from './types'

export interface AsyncQuestionsContextValue {
  closedIds: ReadonlySet<string>
  reply: (toolId: string, text: string | null) => Promise<void>
}

/** Async CLI questions reply through the normal user-message queue, not tool approval. */
export const AsyncQuestionsContext = createContext<AsyncQuestionsContextValue | null>(null)

export function useAsyncQuestionsValue(input: {
  readonly conversationId: string
  readonly messages: Conversation['messages'] | undefined
  readonly getConversation: () => Conversation | null
  readonly isRunning: (conversationId: string) => boolean
  readonly sendWhileRunning: (content: string, attachments: PendingAttachment[]) => void
  readonly enqueueAndDrain: (conversation: Conversation, text: string) => void
  readonly externalClosedState?: readonly [
    Record<string, string[]>,
    Dispatch<SetStateAction<Record<string, string[]>>>,
  ]
}): AsyncQuestionsContextValue {
  const {
    conversationId,
    messages,
    getConversation,
    isRunning,
    sendWhileRunning,
    enqueueAndDrain,
    externalClosedState,
  } = input
  const internalState = useState<Record<string, string[]>>({})
  const [closedAsyncQuestions, setClosedAsyncQuestions] = externalClosedState ?? internalState
  return useMemo(() => {
    const closedIds = new Set(closedAsyncQuestions[conversationId] ?? [])
    // A later user turn supersedes earlier questions, including after app restart.
    let hasLaterUser = false
    for (const message of [...(messages ?? [])].reverse()) {
      if (message.role === 'user') hasLaterUser = true
      if (hasLaterUser) {
        for (const tool of message.tool_calls ?? message.toolCalls ?? []) closedIds.add(tool.id)
      }
    }
    return {
      closedIds,
      reply: async (toolId: string, text: string | null) => {
        const conversation = getConversation()
        if (!conversation || conversation.id !== conversationId) throw new Error('对话已切换，请重试')
        if (text) {
          if (isRunning(conversation.id)) {
            sendWhileRunning(text, [])
          } else {
            enqueueAndDrain(conversation, text)
          }
        }
        setClosedAsyncQuestions((previous) => ({
          ...previous,
          [conversationId]: [...(previous[conversationId] ?? []), toolId],
        }))
      },
    }
  }, [closedAsyncQuestions, conversationId, enqueueAndDrain, getConversation, isRunning, messages, sendWhileRunning, setClosedAsyncQuestions])
}
