import { useCallback, useMemo, useRef, useState } from 'react'
import type { ProjectDevelopment } from '../projectDevelopment'
import type {
  AdditionalDirectory,
  AgentRuntimeConfig,
  ModelRef,
  ThinkingLevel,
  WebSearchMode,
} from '../types'

export interface ComposerDraft {
  providerId: string
  model: string
  knowledgeBaseIds: string[]
  forceKnowledgeSearch: boolean
  additionalDirectories: AdditionalDirectory[]
  thinkingLevel: ThinkingLevel | null
  webSearchMode: WebSearchMode | undefined
  replyModels: ModelRef[]
  agentRuntime: AgentRuntimeConfig
  /** 新对话环境：true = 首次发送时为项目新建独立 worktree（参照 T3 的 Local / New worktree）。 */
  worktree: boolean
}

type ComposerDraftInitial = Pick<
  ComposerDraft,
  'providerId' | 'model' | 'thinkingLevel' | 'agentRuntime'
>

export function useComposerDraft(initial: ComposerDraftInitial | (() => ComposerDraftInitial), project?: ProjectDevelopment | null) {
  const [base, setValue] = useState<ComposerDraft>(() => ({
    ...(typeof initial === 'function' ? initial() : initial),
    knowledgeBaseIds: [],
    forceKnowledgeSearch: false,
    additionalDirectories: [],
    webSearchMode: undefined,
    replyModels: [],
    worktree: false,
  }))

  // Never copy project defaults into remembered global preferences. Explicit
  // choices mask an inherited field until we start another project draft.
  const [choices, setChoices] = useState<{
    project?: ProjectDevelopment | null
    runtime?: boolean
    model?: boolean
    thinking?: boolean
    worktree?: boolean
  }>({ project })
  if (choices.project !== project) setChoices({ project })
  const target = project?.target
  const value = target ? {
    ...base,
    ...(!choices.runtime && target.agentRuntime ? { agentRuntime: target.agentRuntime } : {}),
    ...(!choices.model && target.model && target.providerId ? { model: target.model, providerId: target.providerId } : {}),
    ...(!choices.thinking && target.thinkingLevel ? { thinkingLevel: target.thinkingLevel } : {}),
    worktree: choices.worktree ? base.worktree : Boolean(project?.worktree),
  } : base

  // A delayed settings response must not replace an explicit draft selection.
  const picked = useRef({ runtime: false, thinking: false, model: false })
  const applyDefaults = useCallback((defaults: ComposerDraftInitial) => {
    const explicit = { ...picked.current }
    setValue(current => {
      const agentRuntime = explicit.runtime ? current.agentRuntime : defaults.agentRuntime
      const thinkingLevel = explicit.thinking ? current.thinkingLevel : defaults.thinkingLevel
      const model = explicit.model ? current.model : defaults.model
      const providerId = explicit.model ? current.providerId : defaults.providerId
      if (current.model === model && current.providerId === providerId && current.thinkingLevel === thinkingLevel &&
        (current.agentRuntime === agentRuntime || JSON.stringify(current.agentRuntime) === JSON.stringify(agentRuntime))) return current
      return { ...current, agentRuntime, thinkingLevel, model, providerId }
    })
  }, [])

  const resetProject = useCallback(() => {
    setChoices(current => ({ project: current.project }))
    setValue(current => ({ ...current, worktree: false }))
  }, [])

  const update = useCallback(<K extends keyof ComposerDraft>(key: K, next: ComposerDraft[K]) => {
    setValue((current) => ({ ...current, [key]: next }))
  }, [])

  const setProviderModel = useCallback((providerId: string, model: string) => {
    picked.current.model = true
    setChoices(current => ({ ...current, model: true }))
    setValue((current) => ({ ...current, providerId, model }))
  }, [])

  const resetConversationContext = useCallback(() => {
    setValue((current) => ({
      ...current,
      knowledgeBaseIds: [],
      forceKnowledgeSearch: false,
      additionalDirectories: [],
      worktree: false,
    }))
  }, [])

  // 一包稳定的 setter：整体传给下游 hook 时不必逐个列依赖，身份也不随 value 变。
  const setters = useMemo(() => ({
    setProviderModel,
    resetProject,
    resetConversationContext,
    setProviderId: (next: string) => update('providerId', next),
    setModel: (next: string) => update('model', next),
    setKnowledgeBaseIds: (next: string[]) => update('knowledgeBaseIds', next),
    setForceKnowledgeSearch: (next: boolean) => update('forceKnowledgeSearch', next),
    setAdditionalDirectories: (next: AdditionalDirectory[]) => update('additionalDirectories', next),
    setThinkingLevel: (next: ThinkingLevel | null) => {
      picked.current.thinking = true
      setChoices(current => ({ ...current, thinking: true }))
      update('thinkingLevel', next)
    },
    setWebSearchMode: (next: WebSearchMode | undefined) => update('webSearchMode', next),
    setReplyModels: (next: ModelRef[]) => update('replyModels', next),
    setAgentRuntime: (next: AgentRuntimeConfig) => {
      picked.current.runtime = true
      setChoices(current => ({ ...current, runtime: true }))
      update('agentRuntime', next)
    },
    setWorktree: (next: boolean) => {
      setChoices(current => ({ ...current, worktree: true }))
      update('worktree', next)
    },
  }), [resetConversationContext, resetProject, setProviderModel, update])

  return { value, setters, applyDefaults, ...setters }
}

export type ComposerDraftSetters = ReturnType<typeof useComposerDraft>['setters']
