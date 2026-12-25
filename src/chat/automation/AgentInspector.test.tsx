import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { FlowNode } from '../../api/automationContracts'
import { LangContext } from '../../components/i18n'
import { setBotsSnapshotLocal } from '../bots/botsStore'
import { AgentInspector } from './AgentInspector'

const mocks = vi.hoisted(() => ({
  detectExternalAgents: vi.fn(),
  detectExternalAgentModels: vi.fn(),
}))

vi.mock('../../api/tauri', () => ({
  isTauriRuntime: () => true,
  api: {
    chatMcpListTools: vi.fn(async () => []),
    chatSkillsList: vi.fn(async () => ({ success: true, skills: [] })),
    getSettings: vi.fn(async () => ({ providers: [], favoriteModels: [] })),
  },
}))

vi.mock('../api', () => ({
  chatApi: {
    detectExternalAgents: mocks.detectExternalAgents,
    detectExternalAgentModels: mocks.detectExternalAgentModels,
  },
}))

vi.mock('../../api/externalCliSettings', () => ({
  onExternalAgentsUpdated: vi.fn(async () => () => {}),
}))

vi.mock('../builtinModelCatalog', () => ({
  useBuiltinModelCatalog: () => ({
    providers: [{ id: 'p1', name: 'OpenAI', enabled: true, models: ['gpt-5'], enabledModels: ['gpt-5'] }],
    favoriteModels: [],
  }),
}))

function runtimeNode(runtimeKind: 'builtin' | 'external', externalAgentId = ''): FlowNode {
  return {
    id: 'rt-1',
    type: 'agent.runtime',
    position: { x: 0, y: 0 },
    data: {
      label: 'Runtime',
      agent: {
        prompt: '',
        runtimeKind,
        externalAgentId: runtimeKind === 'external' ? externalAgentId : undefined,
      },
    },
  }
}

describe('AgentInspector shared runtime catalog', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    setBotsSnapshotLocal({ bots: [] })
  })

  it('surfaces external CLI discovery failure with retry and preserves an unavailable bound CLI', async () => {
    mocks.detectExternalAgents
      .mockRejectedValueOnce(new Error('CLI probe failed'))
      .mockResolvedValueOnce([
        { id: 'claude-code', name: 'Claude Code', available: true, models: [] },
      ])
    mocks.detectExternalAgentModels.mockResolvedValue({
      source: 'probed',
      models: [{ id: 'sonnet-4', label: 'Sonnet 4' }],
      reasoningOptions: [],
    })

    render(
      <LangContext.Provider value="zh">
        <AgentInspector
          node={runtimeNode('external', 'codex')}
          slot="runtime"
          onChange={vi.fn()}
        />
      </LangContext.Provider>,
    )

    // Discovery failure is shown explicitly with a retry button (not silently swallowed)
    expect(await screen.findByText('扫描失败，请重试')).toBeInTheDocument()
    const retryBtn = screen.getByRole('button', { name: '重试' })
    // Bound unavailable CLI stays visible instead of being dropped
    expect(screen.getByRole('radio', { name: /Codex · 当前不可用/ })).toBeInTheDocument()

    // Clicking Retry re-runs detection and populates detected external CLIs
    fireEvent.click(retryBtn)
    await waitFor(() => expect(mocks.detectExternalAgents).toHaveBeenCalledTimes(2))
    expect(await screen.findByRole('radio', { name: /Claude Code/ })).toBeInTheDocument()
  })
})
