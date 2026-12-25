import { withPinnedEnvironmentOwner } from '../../api/environmentIpc'
import {
  environmentScopeKey,
  environmentView,
  subscribeEnvironmentView,
  type EnvironmentView,
} from '../../api/environmentView'
import { createWindowStore } from '../../utils/windowStore'
import { chatApi } from '../api'
import { assistantToolPolicy, type ChatAssistant } from '../types'

export type AssistantSaveStatus = 'idle' | 'saving' | 'saved' | 'error'

/**
 * Explicit assistant edit session. There is no autosave timer: only save()
 * writes, and it keeps typing that arrives before the flight finishes.
 */
export interface AssistantDraftState {
  draft: ChatAssistant | null
  revision: number
  acknowledgedRevision: number
  persisted: boolean
  status: AssistantSaveStatus
  error: string
  editing: boolean
  session: number
}

const EMPTY: AssistantDraftState = {
  draft: null,
  revision: 0,
  acknowledgedRevision: 0,
  persisted: false,
  status: 'idle',
  error: '',
  editing: false,
  session: 0,
}

interface AssistantDraftPartition {
  owner: EnvironmentView
  state: AssistantDraftState
  blockedIds: Set<string>
  landedIds: Set<string>
}

export const assistantDraftStore = createWindowStore<AssistantDraftState>(EMPTY)

const partitions = new Map<string, AssistantDraftPartition>()

function ensurePartition(scopeKey = environmentScopeKey(), owner = environmentView()): AssistantDraftPartition {
  let partition = partitions.get(scopeKey)
  if (!partition) {
    partition = {
      owner,
      state: { ...EMPTY },
      blockedIds: new Set<string>(),
      landedIds: new Set<string>(),
    }
    partitions.set(scopeKey, partition)
  } else if (environmentScopeKey(owner) === scopeKey) {
    partition.owner = owner
  }
  return partition
}

function updatePartitionState(
  scopeKey: string,
  recipe: (prev: AssistantDraftState) => AssistantDraftState,
): AssistantDraftState {
  const partition = ensurePartition(scopeKey)
  const next = recipe(partition.state)
  partition.state = next
  if (scopeKey === environmentScopeKey()) {
    assistantDraftStore.setState(() => next)
  }
  return next
}

subscribeEnvironmentView(() => {
  const nextKey = environmentScopeKey()
  const active = ensurePartition(nextKey, environmentView())
  assistantDraftStore.setState(() => active.state)
})

export function assistantSaveLanded(id: string) {
  return ensurePartition().landedIds.has(id)
}

function liveInScope(scopeKey: string, id: string, session: number) {
  const partition = partitions.get(scopeKey)
  if (!partition) return false
  return (
    partition.state.editing &&
    partition.state.session === session &&
    partition.state.draft?.id === id &&
    !partition.blockedIds.has(id)
  )
}

export function resetAssistantDraftStore() {
  for (const partition of partitions.values()) {
    partition.blockedIds.clear()
    partition.landedIds.clear()
  }
  partitions.clear()
  assistantDraftStore.setState((prev) => ({ ...EMPTY, session: prev.session + 1 }))
}

export function normalizeAssistantForDraft(assistant: ChatAssistant): ChatAssistant {
  return {
    ...assistant,
    tool_policy: assistantToolPolicy(assistant),
    description: assistant.description ?? '',
    icon: assistant.icon ?? 'bot',
    color: assistant.color ?? '#6A8FBD',
    source: assistant.source ?? (assistant.built_in ?? assistant.builtIn ? 'builtin' : 'user'),
    system_prompt: assistant.system_prompt ?? assistant.systemPrompt ?? '',
    provider_id: assistant.provider_id ?? assistant.providerId ?? '',
    model: assistant.model ?? '',
    mcp_server_ids: assistant.mcp_server_ids ?? assistant.mcpServerIds ?? [],
    skill_ids: assistant.skill_ids ?? assistant.skillIds ?? [],
    knowledge_base_ids: assistant.knowledge_base_ids ?? assistant.knowledgeBaseIds ?? [],
    enabled: assistant.enabled ?? true,
    installed: assistant.installed ?? true,
    archived: assistant.archived ?? false,
    built_in: assistant.built_in ?? assistant.builtIn ?? false,
    created_at: assistant.created_at ?? assistant.createdAt ?? Math.floor(Date.now() / 1000),
    updated_at: assistant.updated_at ?? assistant.updatedAt ?? Math.floor(Date.now() / 1000),
  }
}

function normalizeStringList(values?: string[], limit = 64): string[] {
  const out: string[] = []
  for (const value of values ?? []) {
    const item = value.trim()
    if (!item || out.includes(item)) continue
    out.push(item)
    if (out.length >= limit) break
  }
  return out
}

function draftPayload(draft: ChatAssistant): ChatAssistant {
  return {
    ...draft,
    name: draft.name.trim(),
    description: draft.description?.trim() ?? '',
    icon: draft.icon?.trim() || 'bot',
    color: draft.color?.trim() || '#6A8FBD',
    source: draft.source || (draft.built_in ?? draft.builtIn ? 'builtin' : 'user'),
    system_prompt: (draft.system_prompt ?? draft.systemPrompt ?? '').trim(),
    provider_id: (draft.provider_id ?? draft.providerId ?? '').trim(),
    model: draft.provider_id ? (draft.model ?? '').trim() : '',
    mcp_server_ids: normalizeStringList(draft.mcp_server_ids ?? draft.mcpServerIds),
    skill_ids: normalizeStringList(draft.skill_ids ?? draft.skillIds),
    knowledge_base_ids: normalizeStringList(draft.knowledge_base_ids ?? draft.knowledgeBaseIds),
    enabled: draft.enabled ?? true,
    installed: draft.installed ?? true,
    archived: false,
    built_in: draft.built_in ?? draft.builtIn ?? false,
    created_at: draft.created_at,
    updated_at: Math.floor(Date.now() / 1000),
  }
}

export function beginAssistantEdit(assistant: ChatAssistant, persisted: boolean) {
  const owner = environmentView()
  const scopeKey = environmentScopeKey(owner)
  const partition = ensurePartition(scopeKey, owner)
  const current = partition.state
  if (current.editing && current.draft?.id === assistant.id) return
  const draft = normalizeAssistantForDraft(assistant)
  updatePartitionState(scopeKey, (prev) => ({
    draft,
    revision: 1,
    acknowledgedRevision: 1,
    persisted,
    status: 'idle',
    error: '',
    editing: true,
    session: prev.session + 1,
  }))
}

/** Back / successful leave. Does not write. */
export function abandonAssistantEdit() {
  const scopeKey = environmentScopeKey()
  updatePartitionState(scopeKey, (prev) => ({ ...EMPTY, session: prev.session + 1 }))
}

export function updateAssistantDraft(recipe: (draft: ChatAssistant) => ChatAssistant) {
  const scopeKey = environmentScopeKey()
  const partition = ensurePartition(scopeKey)
  updatePartitionState(scopeKey, (prev) => {
    if (!prev.editing || !prev.draft || partition.blockedIds.has(prev.draft.id)) return prev
    return {
      ...prev,
      draft: recipe(prev.draft),
      revision: prev.revision + 1,
    }
  })
}

/** Stop a flight from landing on this id. Release if the delete does not succeed. */
export function blockAssistantSave(id: string) {
  const scopeKey = environmentScopeKey()
  const partition = ensurePartition(scopeKey)
  partition.blockedIds.add(id)
  return () => {
    partition.blockedIds.delete(id)
    updatePartitionState(scopeKey, (prev) =>
      prev.draft?.id === id && prev.status === 'saving' ? { ...prev, status: 'idle' } : prev,
    )
  }
}

export function forgetAssistantLanding(id: string) {
  ensurePartition().landedIds.delete(id)
}

export function joinAssistantSave(id: string) {
  const scopeKey = environmentScopeKey()
  return assistantDraftStore.run(`assistant:${scopeKey}:${id}`, async () => {})
}

async function writeAssistantSession(
  scopeKey: string,
  id: string,
  session: number,
  nameRequired: string,
  force: boolean,
) {
  const partition = partitions.get(scopeKey)
  if (!partition || !liveInScope(scopeKey, id, session)) return
  let persisted = partition.state.persisted
  let mustWrite = force
  while (liveInScope(scopeKey, id, session)) {
    const snap = partition.state
    if (!snap.draft) return
    if (!mustWrite && persisted && snap.revision === snap.acknowledgedRevision) {
      updatePartitionState(scopeKey, (prev) => {
        if (!liveInScope(scopeKey, id, session) || prev.revision !== prev.acknowledgedRevision) return prev
        if (prev.status === 'saved' && prev.error === '') return prev
        return { ...prev, status: 'saved', error: '', persisted: true }
      })
      if (!liveInScope(scopeKey, id, session)) return
      const after = partition.state
      if (after.revision !== after.acknowledgedRevision) continue
      return
    }
    mustWrite = false
    const revision = snap.revision
    const body = draftPayload(snap.draft)
    if (!body.name) {
      updatePartitionState(scopeKey, (prev) =>
        liveInScope(scopeKey, id, session) ? { ...prev, status: 'error', error: nameRequired } : prev,
      )
      return
    }
    updatePartitionState(scopeKey, (prev) =>
      liveInScope(scopeKey, id, session) ? { ...prev, status: 'saving', error: '' } : prev,
    )
    if (!liveInScope(scopeKey, id, session)) return
    try {
      const saved = await withPinnedEnvironmentOwner(partition.owner, () =>
        persisted ? chatApi.updateAssistant(body) : chatApi.createAssistant(body),
      )
      persisted = true
      partition.landedIds.add(saved.id || id)
      if (!liveInScope(scopeKey, id, session)) return
      const normalized = normalizeAssistantForDraft(saved)
      updatePartitionState(scopeKey, (prev) => {
        if (!liveInScope(scopeKey, id, session) || !prev.draft) return prev
        if (prev.revision !== revision) {
          return {
            ...prev,
            persisted: true,
            acknowledgedRevision: revision,
            status: 'saving',
          }
        }
        return {
          ...prev,
          draft: normalized,
          revision,
          acknowledgedRevision: revision,
          persisted: true,
          status: 'saved',
          error: '',
        }
      })
    } catch (err) {
      if (!liveInScope(scopeKey, id, session)) return
      const message = err instanceof Error ? err.message : String(err)
      updatePartitionState(scopeKey, (prev) =>
        liveInScope(scopeKey, id, session) ? { ...prev, status: 'error', error: message } : prev,
      )
      return
    }
  }
}

async function drainAssistant(
  scopeKey: string,
  id: string,
  session: number,
  nameRequired: string,
): Promise<ChatAssistant | null> {
  for (;;) {
    await assistantDraftStore.run(`assistant:${scopeKey}:${id}`, () =>
      writeAssistantSession(scopeKey, id, session, nameRequired, true),
    )
    const partition = partitions.get(scopeKey)
    const after = partition?.state
    if (!after || !liveInScope(scopeKey, id, session)) return null
    if (after.status === 'error') return null
    if (after.persisted && after.revision === after.acknowledgedRevision && after.draft) return after.draft
  }
}

export function saveAssistantDraft(nameRequired: string): Promise<ChatAssistant | null> {
  const owner = environmentView()
  const scopeKey = environmentScopeKey(owner)
  const partition = ensurePartition(scopeKey, owner)
  const start = partition.state
  if (!start.editing || !start.draft) return Promise.resolve(null)
  if (partition.blockedIds.has(start.draft.id)) return Promise.resolve(null)
  return drainAssistant(scopeKey, start.draft.id, start.session, nameRequired)
}
