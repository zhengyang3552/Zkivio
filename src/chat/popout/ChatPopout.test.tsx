import { memo } from 'react'
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { i18n, LangContext, type Lang } from '../../components/i18n'
import { PendingInteractionSlot } from '../PendingInteractionSlot'
import type { RunInteractionSnapshot } from '../runInteractionInbox'
import type { AgentRuntimeConfig } from '../types'

describe('ChatPopout PendingInteractionSlot parity', () => {
  it('renders split security warnings, localized session consent, and persists approved external sandbox', async () => {
    const onResolveToolConfirm = vi.fn().mockResolvedValue(true)
    const onResolveSessionConsent = vi.fn().mockResolvedValue(true)
    const onDismissUserPrompt = vi.fn()
    const onPersistApprovedSandbox = vi.fn().mockResolvedValue(undefined)
    const runtime: AgentRuntimeConfig = { kind: 'external', externalAgentId: 'claude', externalSandbox: 'plan' }

    const snapshot: RunInteractionSnapshot = {
      activeConversationId: 'pop-1',
      toolConfirm: {
        conversationId: 'pop-1',
        runId: 'run-1',
        interactionId: 'int-1',
        toolCallId: 'tc-1',
        name: 'ExitPlanMode',
        source: 'external_cli',
        serverId: null,
        argumentsPreview: 'Security warning: Will execute commands outside workspace\nStep 1: deploy.sh',
      },
      toolConfirmSubmitting: false,
      toolConfirmError: '',
      sessionConsent: {
        conversationId: 'pop-1',
        runId: 'run-1',
      } as never,
      sessionConsentSubmitting: false,
      sessionConsentError: '',
      userPrompt: null,
      userPromptDraft: null,
      pendingToolConversationIds: ['pop-1'],
      waitingConversations: new Map(),
    }

    render(
      <LangContext.Provider value="en">
        <PendingInteractionSlot
          snapshot={snapshot}
          activeAgentRuntime={runtime}
          onResolveToolConfirm={onResolveToolConfirm}
          onResolveSessionConsent={onResolveSessionConsent}
          onDismissUserPrompt={onDismissUserPrompt}
          onPersistApprovedSandbox={onPersistApprovedSandbox}
        />
      </LangContext.Provider>,
    )

    // Security warning is split out from the detail payload.
    expect(screen.getByText('Will execute commands outside workspace')).toBeInTheDocument()
    expect(screen.getByText('Step 1: deploy.sh')).toBeInTheDocument()

    // Approving plan with auto-approve resolves tool confirm and persists the approved sandbox.
    fireEvent.click(screen.getByRole('button', { name: /批准并自动放行/ }))
    await waitFor(() => {
      expect(onResolveToolConfirm).toHaveBeenCalledWith('int-1', true, false, 'bypassPermissions')
      expect(onPersistApprovedSandbox).toHaveBeenCalledWith('pop-1', runtime, 'bypassPermissions')
    })

    // Session consent uses i18n (English) rather than hardcoded Chinese.
    expect(screen.getByText(i18n.en.chatConsentTitle)).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: new RegExp(i18n.en.chatConsentAllow) }))
    expect(onResolveSessionConsent).toHaveBeenCalledWith(true)
  })

  it('awaits ensureLocale before updating lang in standalone ChatPopout so memoized MessageList renders English', async () => {
    const prevHash = window.location.hash
    window.location.hash = '#chat/popout/pop-1'
    vi.resetModules()

    vi.doMock('../../api/settingsCache', () => ({
      getSettingsCached: vi.fn(async () => ({ settingsLanguage: 'en' })),
      subscribeSettings: vi.fn(() => () => {}),
    }))
    vi.doMock('../../api/chatProtocol', () => ({
      configureChatProtocolFilter: vi.fn(),
    }))
    vi.doMock('../InputBar', () => ({ InputBar: () => null }))
    vi.doMock('../PendingInteractionSlot', () => ({ PendingInteractionSlot: () => null }))
    vi.doMock('../subagents/DelegationConversationStatus', () => ({ DelegationOrigin: () => null }))
    vi.doMock('../streamingStore', () => ({
      useStreamCoarse: () => ({ streaming: false, streamFrozen: false }),
    }))
    vi.doMock('../subagents/useBackgroundTaskWait', () => ({ useBackgroundTaskWait: () => null }))
    vi.doMock('../subagents/AgentHub', () => ({ SubagentSidebar: () => null }))
    vi.doMock('../hooks/useDockSubagent', () => ({
      useDockSubagent: () => ({ selection: null, close: vi.fn() }),
    }))
    vi.doMock('../subagents/GoalCard', () => ({ GoalCard: () => null }))
    vi.doMock('../ChatTitlebar', () => ({ ChatTitlebar: () => null }))
    vi.doMock('./PopoutTitlebar', () => ({ PopoutTitlebar: () => null }))
    vi.doMock('../../components/AppDialog', () => ({ AppDialogHost: () => null }))
    vi.doMock('../bots/BotDirectHistory', () => ({
      BotDirectHistoryProvider: ({ children }: { children: unknown }) => children,
      BotDirectHistorySurface: ({ children }: { children: unknown }) => children,
    }))
    vi.doMock('./usePopoutSession', () => ({
      usePopoutSession: (_id: string, lang: Lang) => ({
        conversation: null,
        runtime: { kind: 'builtin' },
        externalAgent: null,
        usesExternalRuntime: false,
        approvalPolicy: 'default',
        handleRuntimeChange: vi.fn(),
        handleModelChange: vi.fn(),
        handleExternalModelChange: vi.fn(),
        handleThinkingLevelChange: vi.fn(),
        handleApprovalPolicyChange: vi.fn(),
        handleSandboxChange: vi.fn(),
        handleSwitchBranch: vi.fn(),
        workdir: '',
        projectName: '',
        loadError: '',
        streamError: '',
        hookWarning: { hookName: 'Lint', event: 'pre_tool', message: 'failed' },
        dismissHookWarning: vi.fn(),
        cancellingInteractions: true,
        interactionSnapshot: {},
        resolvePendingToolConfirm: vi.fn(),
        resolveSessionConsent: vi.fn(),
        dismissPendingUserPrompt: vi.fn(),
        persistApprovedExternalSandbox: vi.fn(),
        editGoal: vi.fn(),
        pauseGoal: vi.fn(),
        resumeGoal: vi.fn(),
        cancelGoal: vi.fn(),
        inputBarProps: { disabled: false },
        messageListProps: { lang, onOpenConversation: vi.fn() },
      }),
    }))

    const i18nMod = await import('../../components/i18n')
    const MemoizedMessageList = memo(function MockMessageList({ lang }: { lang: Lang }) {
      // Mirrors MessageList reading i18n[lang] inside React.memo:
      // if ChatPopout calls setLang('en') before ensureLocale('en') resolves,
      // this memoized component caches Chinese forever.
      return <div data-testid="popout-msg-list">{i18nMod.i18n[lang].chatJumpToBottom}</div>
    })
    vi.doMock('../MessageList', () => ({ MessageList: MemoizedMessageList }))

    try {
      i18nMod.__resetLazyLocalesForTest()
      expect(i18nMod.isLocaleLoaded('en')).toBe(false)

      const { default: ChatPopout } = await import('./ChatPopout')
      render(<ChatPopout />)

      await waitFor(() => {
        expect(i18nMod.isLocaleLoaded('en')).toBe(true)
        expect(screen.getByTestId('popout-msg-list')).toHaveTextContent('Jump to bottom')
      })
      expect(screen.getByRole('button', { name: 'Dismiss' })).toBeInTheDocument()
      await i18nMod.ensureLocale('en')
    } finally {
      window.location.hash = prevHash
      vi.resetModules()
    }
  })
})
