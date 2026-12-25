import { act, renderHook } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import type { AgentRuntimeConfig } from '../types'
import { useComposerDraft } from './useComposerDraft'

const BUILTIN: AgentRuntimeConfig = { kind: 'builtin' }
const EXTERNAL: AgentRuntimeConfig = {
  kind: 'external',
  externalAgentId: 'codex',
  externalSandbox: 'workspace-write',
}

describe('useComposerDraft', () => {
  it('reads initial window choices once and preserves the draft on repeated identical defaults', () => {
    const defaults = { providerId: 'p', model: 'm', agentRuntime: EXTERNAL, thinkingLevel: null }
    const read = vi.fn(() => defaults)
    const { result, rerender } = renderHook(() => useComposerDraft(read))
    const first = result.current.value
    rerender()
    act(() => result.current.applyDefaults({ ...defaults, agentRuntime: { ...EXTERNAL } }))
    expect(result.current.value).toBe(first)
    expect(read).toHaveBeenCalledOnce()
  })

  it('owns the complete new-conversation draft as one state transition', () => {
    const { result } = renderHook(() => useComposerDraft({
      providerId: 'provider-a',
      model: 'model-a',
      agentRuntime: BUILTIN,
      thinkingLevel: 'high',
    }))

    act(() => {
      result.current.setKnowledgeBaseIds(['kb-1'])
      result.current.setForceKnowledgeSearch(true)
      result.current.setAdditionalDirectories([{ path: 'C:/work' }])
      result.current.setWebSearchMode('third_party')
      result.current.setReplyModels([{ provider_id: 'provider-b', model: 'model-b' }])
    })

    expect(result.current.value).toMatchObject({
      providerId: 'provider-a',
      model: 'model-a',
      knowledgeBaseIds: ['kb-1'],
      forceKnowledgeSearch: true,
      additionalDirectories: [{ path: 'C:/work' }],
      thinkingLevel: 'high',
      webSearchMode: 'third_party',
      replyModels: [{ provider_id: 'provider-b', model: 'model-b' }],
      agentRuntime: BUILTIN,
    })
  })

  it('resets conversation-scoped context while preserving remembered preferences', () => {
    const { result } = renderHook(() => useComposerDraft({
      providerId: 'provider-a',
      model: 'model-a',
      agentRuntime: BUILTIN,
      thinkingLevel: 'medium',
    }))

    act(() => {
      result.current.setKnowledgeBaseIds(['kb-1'])
      result.current.setForceKnowledgeSearch(true)
      result.current.setAdditionalDirectories([{ path: 'C:/work' }])
      result.current.setWebSearchMode('builtin')
      result.current.setReplyModels([{ provider_id: 'provider-b', model: 'model-b' }])
      result.current.setProviderModel('provider-c', 'model-c')
      result.current.setAgentRuntime(EXTERNAL)
      result.current.resetConversationContext()
    })

    expect(result.current.value).toEqual({
      providerId: 'provider-c',
      model: 'model-c',
      knowledgeBaseIds: [],
      forceKnowledgeSearch: false,
      additionalDirectories: [],
      thinkingLevel: 'medium',
      webSearchMode: 'builtin',
      replyModels: [{ provider_id: 'provider-b', model: 'model-b' }],
      agentRuntime: EXTERNAL,
      worktree: false,
    })
  })

  it('updates provider and model atomically', () => {
    const { result } = renderHook(() => useComposerDraft({
      providerId: '',
      model: '',
      agentRuntime: BUILTIN,
      thinkingLevel: null,
    }))

    act(() => result.current.setProviderModel('provider-a', 'model-a'))

    expect(result.current.value.providerId).toBe('provider-a')
    expect(result.current.value.model).toBe('model-a')
  })
})

it('resolves host defaults without overriding an explicit selection made during the read', () => {
  const { result } = renderHook(() => useComposerDraft({
    providerId: '', model: '', agentRuntime: BUILTIN, thinkingLevel: null,
  }))
  act(() => result.current.applyDefaults({
    providerId: 'win', model: 'win-model', agentRuntime: EXTERNAL, thinkingLevel: 'high',
  }))
  expect(result.current.value).toMatchObject({ agentRuntime: EXTERNAL, model: 'win-model', thinkingLevel: 'high' })
  act(() => {
    result.current.setAgentRuntime(BUILTIN)
    result.current.setThinkingLevel(null)
    result.current.setProviderModel('other', 'other-model')
    result.current.applyDefaults({ providerId: 'win', model: 'stale', agentRuntime: EXTERNAL, thinkingLevel: 'high' })
  })
  expect(result.current.value).toMatchObject({ agentRuntime: BUILTIN, model: 'other-model', thinkingLevel: null })
})
