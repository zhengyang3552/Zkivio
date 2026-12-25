import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { api } from '../../api/tauri'
import {
  isBotKickoffMessage,
  isBotSyntheticUserMessage,
  parseBotDirectPromptHeader,
  parseBotDirectPromptMessageId,
  parseBotSystemTurnMessage,
  summarizeBotSystemTurnPreview,
  type BotItem,
  type BotSummary,
} from '../../api/botContracts'
import { mcpActionReceipt } from '../centers/mcpActionReceipts'
import { McpActionReceipt } from '../centers/McpActionReceipt'
import { BotSystemTurnCard } from '../MessageBubble'
import { hasEstablishedRuntime, isPlainBlankConversation } from '../conversationFields'
import type { Conversation, ConversationListItem } from '../types'
import { BotChatsPanel } from './BotChatsPanel'
import { BotItemsPanel } from './BotItemsPanel'
import { BotSettingsPanel } from './BotSettingsPanel'
import { BotSoulMemoryPanel, resetBotSoulMemoryDraftsForTest } from './BotSoulMemoryPanel'
import { NewBotModal } from './NewBotModal'
import * as targetedCommands from '../../environment-runtime/targetedCommand'
import { getSharedEnvironmentRegistry, normalizeShellSnapshot } from '../../environment-runtime/public/index'
import { selectEnvironmentView } from '../../api/environmentView'
import * as appNoticeStore from '../../components/appNoticeStore'
import * as dialogQueue from '../../components/dialogQueue'
import { chatApi } from '../api'
import { SidebarDeviceProvider } from '../devices/SidebarDevices'
import { SidebarBotsSection } from './SidebarBotsSection'
import { setBotsSnapshotLocal } from './botsStore'
import { kbListLibraries } from '../knowledge/knowledgeBase'

vi.mock('../knowledge/knowledgeBase', () => ({
  kbListLibraries: vi.fn(async () => []),
  onKbIndex: vi.fn(async () => () => {}),
}))

vi.mock('../../api/tauri', () => ({
  isTauriRuntime: () => false,
  api: {
    getSettings: vi.fn(async () => ({
      version: { epoch: 'test', revision: 1 },
      settings: { providers: [], favoriteModels: [] },
    })),
    botsGetSnapshot: vi.fn(async () => ({ bots: [] })),
    botsGetPeerRequest: vi.fn(),
    onBotPeerChanged: vi.fn(),
    botsListTemplates: vi.fn(async () => [
      {
        id: 'daily_chief',
        category: 'daily',
        name: '首席日常助理',
        line: '统筹日程、待办事项与信息跟进',
        purpose: '统筹日常优先事项，把零散事务收拢成清晰可交付的结论与行动项。',
        watches: '每日待办、跨天卡点',
        does: '拆解事项、跟进进度、输出简报',
        reports: '一页清晰结论卡',
        firstChat: '先问清日常工作节奏',
        mascot: 'sunbird',
        color: '#fde68a',
        examples: ['帮我梳理今天最重要的三件事'],
        skills: [
          { id: 'daily-briefing', name: 'daily-briefing', line: '结构化晨报与复盘' },
        ],
        schedules: [
          {
            id: 'morning_brief',
            name: '每日晨间梳理',
            whenLabel: '每天 09:00',
            whatLabel: '检查挂起事项并输出今日重点',
            schedule: { kind: 'daily', hour: 9, minute: 0 },
            prompt: '请梳理今日重点事项。',
          },
        ],
      },
    ]),
    botsCreate: vi.fn(),
    botsUpdate: vi.fn(),
    botsDelete: vi.fn(),
    botsReorder: vi.fn(),
    botsOpenHomeChat: vi.fn(),
    botsCreateTopicChat: vi.fn(),
    botsReadHomeDoc: vi.fn(),
    botsWriteHomeDoc: vi.fn(),
    botsListMemoryHistory: vi.fn(),
    botsUndoMemoryChange: vi.fn(),
    botsRunTidyUpNow: vi.fn(),
    botsListItems: vi.fn(),
    botsGetItemDetail: vi.fn(),
    botsSaveItem: vi.fn(),
    botsCommentItem: vi.fn(),
    botsAnswerNeedsYou: vi.fn(),
    botsMarkItemsSeen: vi.fn(),
    botGroupRoomsList: vi.fn(async () => []),
    botGroupRoomPage: vi.fn(),
    botGroupRoomCreate: vi.fn(),
    botGroupRoomUpdate: vi.fn(),
    botGroupRoomsReorder: vi.fn(async () => {}),
    botGroupRoomDelete: vi.fn(async () => {}),
    botGroupRoomSend: vi.fn(),
    botGroupRoomStop: vi.fn(),
    botGroupRoomContinue: vi.fn(),
    botGroupThreadCreate: vi.fn(),
    botGroupThreadRename: vi.fn(),
    botGroupThreadDelete: vi.fn(),
    onBotGroupRoomChanged: vi.fn(async () => () => {}),
    openLocalFile: vi.fn(async () => {}),
    onBotsChanged: vi.fn(async () => () => {}),
    scheduledTasksSnapshot: vi.fn(async () => ({ tasks: [], liveRuns: [] })),
    onScheduledTasksChanged: vi.fn(async () => () => {}),
    automationList: vi.fn(async () => []),
    onAutomationChanged: vi.fn(async () => () => {}),
    onAutomationRun: vi.fn(async () => () => {}),
    onChatConversationsChanged: vi.fn(async () => () => {}),
  },
}))

vi.mock('../../api/externalCliSettings', () => ({
  onExternalAgentsUpdated: vi.fn(async () => () => {}),
  externalCliSettingsApi: {
    detectExternalAgents: vi.fn(async () => [
      {
        id: 'codex',
        name: 'Codex',
        available: true,
        disabled: false,
        models: [],
        sandboxOptions: [
          { id: 'plan', label: '计划 (只读)' },
          { id: 'danger-full-access', label: '完全 (默认)' },
        ],
      },
    ]),
    detectExternalAgentModels: vi.fn(async () => ({
      source: 'probed' as const,
      models: [
        { id: 'gpt-5.4', label: 'GPT-5.4' },
        { id: 'gpt-5.4-mini', label: 'GPT-5.4 Mini' },
      ],
      reasoningOptions: [
        { id: 'low', label: 'low' },
        { id: 'high', label: 'high' },
      ],
      currentModel: 'gpt-5.4',
      currentReasoning: 'high',
    })),
  },
}))

const sampleBot: BotSummary = {
  id: 'bot_1',
  slug: 'chief',
  name: '小管家',
  avatar: { kind: 'mascot', id: 'sunbird' },
  color: '#fde68a',
  homeConversationId: 'conv_home_1',
  runtime: { followDefault: true, agentRuntime: { kind: 'builtin' } },
  inheritGlobalL1: true,
  paused: false,
  firstRun: false,
  templateId: 'daily_chief',
  tidyUp: {
    enabled: true,
    every: 'night',
    consecutiveFailures: 0,
  },
  itemsStaleDays: 7,
  itemsSeenEventId: 0,
  connector: null,
  sortOrder: 0,
  createdAt: 1700000000,
  updatedAt: 1700000100,
  homePath: '/tmp/bots/chief',
  soulSummary: '统筹日常优先事项',
  needsYouCount: 1,
  workingCount: 0,
  waitingCount: 0,
  unseenItemActivity: false,
}

beforeEach(() => {
  HTMLDialogElement.prototype.showModal = vi.fn(function (this: HTMLDialogElement) {
    this.setAttribute('open', '')
  })
  HTMLDialogElement.prototype.close = vi.fn(function (this: HTMLDialogElement) {
    this.removeAttribute('open')
  })
  selectEnvironmentView('', true)
  resetBotSoulMemoryDraftsForTest()
  setBotsSnapshotLocal({ bots: [sampleBot] })
  vi.clearAllMocks()
})

afterEach(() => {
  window.localStorage.removeItem('kivio-chat-sidebar-bots-collapsed')
  window.localStorage.removeItem('kivio-chat-dev-conversations')
  delete document.documentElement.dataset.remoteWeb
  selectEnvironmentView('', true)
  resetBotSoulMemoryDraftsForTest()
  setBotsSnapshotLocal({ bots: [] })
})

describe('BotsWorkbench', () => {
  it('keeps Bot rows, counters and previews stable across project owners, even with duplicate IDs', () => {
    const hosts = ['Mac', 'Studio'].map(label => ({
      target: { kind: 'KivioLink' as const, environmentId: label, label }, enabled: true, profile: null,
    }))
    const bots = [
      { ...sampleBot, needsYouCount: 0, workingCount: 2 },
      { ...sampleBot, name: '工作站助手' },
    ]
    const catalog = hosts.map(({ target: { environmentId } }, index) => ({
      environmentId, label: environmentId, ready: true, online: true, loading: false,
      partial: false, tasks: [], pending: [],
      snapshot: normalizeShellSnapshot({ bots: [bots[index]], threads: [
        { id: 'topic', title: environmentId + ' 话题', botId: sampleBot.id, updatedAt: 1 },
      ] }),
    }))
    const props = {
      lang: 'zh' as const, conversationPins: {}, onSaveConversationPins: vi.fn(),
      onSelectConversation: vi.fn(), onNavigateDevice: vi.fn(),
      onRenameConversation: vi.fn(), onRegenerateConversationTitle: vi.fn(),
      onTogglePinConversation: vi.fn(), onArchiveConversation: vi.fn(),
      onExportConversation: vi.fn(), onDeleteConversation: vi.fn(), onSidebarMutated: vi.fn(),
    }
    function view(owner: string) {
      const runtime = { ...getSharedEnvironmentRegistry().getSnapshot(), defaultEnvironmentId: 'Mac', entries: hosts }
      const devices = catalog.filter(host => host.environmentId !== owner)
      const conversations = [{
        id: 'topic', title: owner + ' 话题', bot_id: sampleBot.id,
        created_at: 1, updated_at: 1, message_count: 0, preview: '', provider_id: '', model: '',
      }]
      return <SidebarDeviceProvider enabled={false}>
        <SidebarBotsSection {...props} conversations={conversations}
          directory={{ hosts, catalog, runtime, devices, owner, refresh: vi.fn() }} />
      </SidebarDeviceProvider>
    }
    setBotsSnapshotLocal({ bots: [bots[0]] })
    const { container, rerender } = render(view('Mac'))
    const checkRows = () => {
      const rows = container.querySelectorAll('.kv-bot-sidebar-row')
      expect(rows).toHaveLength(2)
      expect(rows[0]).toHaveTextContent('小管家')
      expect(rows[0].querySelector('.kv-bot-count-pill')).toHaveTextContent('2')
      expect(rows[1]).toHaveTextContent('工作站助手')
      for (const [index, row] of Array.from(rows).entries()) {
        expect(row.querySelector('.kv-bot-row-actions')).toBeInTheDocument()
        expect(row.querySelector('.kv-bot-avatar-momo')).toHaveStyle({ height: '22px' })
        expect(row.querySelector('[role="img"]')).toBeNull()
        const button = row.querySelector('button[aria-description]')
        expect(button).toHaveAttribute('aria-description', catalog[index].label)
        expect(button?.getAttribute('title')).toContain(catalog[index].label)
      }
    }
    checkRows()
    fireEvent.click(screen.getAllByLabelText('展开子话题')[0])
    expect(screen.getByText('Mac 话题').closest('.kv-bot-collapse')).toHaveClass('is-open')
    act(() => setBotsSnapshotLocal({ bots: [bots[1]] }))
    rerender(view('Studio'))
    checkRows()
    expect(screen.getByText('Mac 话题').closest('.kv-bot-collapse')).toHaveClass('is-open')
    expect(screen.getByText('Studio 话题').closest('.kv-bot-collapse')).not.toHaveClass('is-open')
    fireEvent.click(screen.getByRole('button', { name: 'Bots' }))
    const preview = screen.getByTitle('小管家 · Mac')
    expect(preview.querySelector('.kv-bot-avatar-momo')).toHaveStyle({ height: '22px' })
    expect(screen.getByTitle('工作站助手 · Studio')).toBeInTheDocument()
    fireEvent.click(preview)
    expect(props.onNavigateDevice).toHaveBeenCalledWith({
      kind: 'bot', environmentId: 'Mac', id: sampleBot.id, homeConversationId: sampleBot.homeConversationId,
    })
    expect(props.onSelectConversation).not.toHaveBeenCalled()
    act(() => setBotsSnapshotLocal({ bots: [bots[0]] }))
    rerender(view('Mac'))
    expect(screen.getByTitle('小管家 · Mac')).toBeInTheDocument()
    expect(screen.getByTitle('工作站助手 · Studio')).toBeInTheDocument()
  })

  it('detects first-run kickoff and structured Bot wakeup/peer messages cleanly', () => {
    expect(isBotKickoffMessage('[Kivio Bot: first-run setup]\nBot 刚创建完成。')).toBe(true)
    expect(summarizeBotSystemTurnPreview('[Kivio Bot: first-run setup]\nBot 刚创建完成。')).toBe('初始建档引导')
    expect(isBotKickoffMessage('普通用户消息')).toBe(false)
    expect(isBotKickoffMessage('')).toBe(false)

    const wakeupRaw =
      '[事项看板唤醒 · 事项 #1「确认周五周报接收范围」]\n主人已完成拍板选择：\n- 发给谁？ -> 仅核心组\n\n请根据上述最新进展继续推进事项 #1，完成后记得用 `bot_items` 更新状态。'
    expect(isBotSyntheticUserMessage(wakeupRaw)).toBe(true)
    expect(parseBotSystemTurnMessage(wakeupRaw)).toEqual({
      kind: 'item_wakeup',
      header: '事项看板唤醒 · 事项 #1「确认周五周报接收范围」',
      lines: ['主人已完成拍板选择：', '- 发给谁？ -> 仅核心组'],
    })

    const workConvHandoffRaw =
      '[工作会话协同请求 · 来自对话「登录模块联调」(conv: `conv_work_9`) · 类型：handoff · 主题：整理接口文档与回归验收]\n这是一项正式移交…\n\n<peer_bot_message from="登录模块联调">\n登录接口已通过自测，请接手整理文档并盯测试验收。\n</peer_bot_message>'
    expect(summarizeBotSystemTurnPreview(workConvHandoffRaw)).toBe(
      '来自对话「登录模块联调」的任务移交：整理接口文档与回归验收',
    )
    expect(parseBotSystemTurnMessage(workConvHandoffRaw)).toEqual({
      kind: 'work_request',
      senderName: '登录模块联调',
      sourceConversationId: 'conv_work_9',
      purpose: 'handoff',
      subject: '整理接口文档与回归验收',
      body: '登录接口已通过自测，请接手整理文档并盯测试验收。',
    })

    const directPromptRaw =
      '[Bot 私聊]\n> 来自「邮件管家」 · 确认注册邮件\n> 工作邮箱十点收到确认信。\n\n本条消息 ID：msg_dm_1。请用 bot_send(action=reply) 显式发信。'
    expect(parseBotDirectPromptHeader(directPromptRaw)).toEqual({
      senderName: '邮件管家',
      subject: '确认注册邮件',
    })
    expect(isBotSyntheticUserMessage(directPromptRaw)).toBe(true)
    expect(parseBotDirectPromptMessageId(directPromptRaw.replace('> 工作邮箱', '> 本条消息 ID：msg_dm_quoted。\n> 工作邮箱'))).toBe('msg_dm_1')
    expect(summarizeBotSystemTurnPreview(directPromptRaw)).toBe('来自「邮件管家」的私聊：确认注册邮件')

    const remoteReplyLegacyRaw =
      '[跨设备 Bot 协作回执 · completed · 5dd3652c-3870-46c7-8000-c3ed6a33bd99 · 55e6420d]\n以下是对方的回复，请结合原任务继续处理。\n\n<peer_bot_reply>\n你好！我是「PR 与 CI 守护官」，已就绪。\n</peer_bot_reply>'
    expect(isBotSyntheticUserMessage(remoteReplyLegacyRaw)).toBe(true)
    expect(summarizeBotSystemTurnPreview(remoteReplyLegacyRaw)).toBe('消息来自「PR 与 CI 守护官」')
    expect(parseBotSystemTurnMessage(remoteReplyLegacyRaw)).toEqual({
      kind: 'work_reply',
      senderName: 'PR 与 CI 守护官',
      replyKind: 'completed',
      body: '你好！我是「PR 与 CI 守护官」，已就绪。',
    })

    const remoteReplyFallbackRaw =
      '[跨设备 Bot 协作回执 · needs_input · 5dd3652c-3870-46c7-8000-c3ed6a33bd99 · 55e6420d]\n说明\n\n<peer_bot_reply>\n请提供 PR 号。\n</peer_bot_reply>'
    expect(parseBotSystemTurnMessage(remoteReplyFallbackRaw)).toEqual({
      kind: 'work_reply',
      senderName: '远端数字员工',
      replyKind: 'needs_input',
      body: '请提供 PR 号。',
    })
  })

  it('produces bot-send action receipts for both native on-demand and Kivio-server MCP calls', () => {
    const nativeOnDemandHandoff = mcpActionReceipt({
      id: 'tc_1',
      name: 'write',
      source: 'native',
      status: 'completed',
      arguments: JSON.stringify({
        path: 'tool://bot_send',
        content: JSON.stringify({
          action: 'send',
          to: '日常全能助理',
          purpose: 'handoff',
          subject: '跟进发布验收',
          body: '请验收预发环境',
        }),
      }),
      structuredContent: {
        receiptKind: 'work_request',
        status: 'queued',
        toBotId: 'bot_1',
        toBotName: '日常全能助理',
        purpose: 'handoff',
        targetConversationId: 'conv_bot_home_1',
      },
    } as never)
    expect(nativeOnDemandHandoff).toEqual({
      resource: 'bot-send',
      delivery: 'queued',
      toBotId: 'bot_1',
      toBotName: '日常全能助理',
      purpose: 'handoff',
      subject: '跟进发布验收',
      body: '请验收预发环境',
      targetConversationId: 'conv_bot_home_1',
    })

    const mcpToolCallQuestion = mcpActionReceipt({
      id: 'tc_2',
      name: 'mcp__Kivio-server__tool_call',
      serverName: 'Kivio-server',
      source: 'external_cli',
      status: 'completed',
      arguments: JSON.stringify({
        name: 'bot_send',
        arguments: {
          action: 'send',
          to: '@daily-assistant',
          purpose: 'question',
          subject: '核对客户名单路径',
          body: '上次整理的名单在哪个文件？',
        },
      }),
      result: JSON.stringify({
        content: [
          {
            type: 'text',
            text: JSON.stringify({
              receiptKind: 'work_request',
              status: 'deduplicated',
              messageId: 'msg_peer_existing',
              toBotId: 'bot_1',
              toBotName: '日常全能助理',
              purpose: 'question',
              targetConversationId: 'conv_bot_home_1',
            }),
          },
        ],
      }),
    } as never)
    expect(mcpToolCallQuestion).toEqual({
      resource: 'bot-send',
      delivery: 'deduplicated',
      requestId: 'msg_peer_existing',
      messageId: 'msg_peer_existing',
      toBotId: 'bot_1',
      toBotName: '日常全能助理',
      purpose: 'question',
      subject: '核对客户名单路径',
      body: '上次整理的名单在哪个文件？',
      targetConversationId: 'conv_bot_home_1',
    })

    const mcpCreateAndDispatch = mcpActionReceipt({
      id: 'tc_3',
      name: 'mcp__Kivio-server__tool_call',
      serverName: 'Kivio-server',
      source: 'external_cli',
      status: 'completed',
      arguments: JSON.stringify({
        name: 'bot_send',
        arguments: {
          action: 'create',
          name: '架构审查员',
          task: '检查模块边界与测试覆盖',
        },
      }),
      result: JSON.stringify({
        content: [
          {
            type: 'text',
            text: JSON.stringify({
              receiptKind: 'bot_created',
              status: 'created_and_dispatched',
              bot: {
                id: 'bot_rev_1',
                slug: 'pr-reviewer',
                name: '架构审查员',
                avatar: { kind: 'mascot', id: 'owl' },
                color: '#6d48e5',
                homeConversationId: 'conv_bot_rev_home',
              },
              delivery: {
                receiptKind: 'work_request',
                status: 'queued',
                messageId: 'msg_peer_create_1',
                purpose: 'handoff',
                targetConversationId: 'conv_bot_rev_home',
              },
            }),
          },
        ],
      }),
    } as never)
    expect(mcpCreateAndDispatch).toEqual({
      resource: 'bot-send',
      delivery: 'created_and_dispatched',
      requestId: 'msg_peer_create_1',
      toBotId: 'bot_rev_1',
      toBotName: '架构审查员',
      purpose: 'handoff',
      targetConversationId: 'conv_bot_rev_home',
      embeddedAvatar: { kind: 'mascot', id: 'owl' },
      embeddedColor: '#6d48e5',
    })
  })

  it('updates the original handoff card when its reply status changes', async () => {
    let changed: ((id: string) => void) | undefined
    const stopListening = vi.fn()
    vi.mocked(api.onBotPeerChanged).mockImplementationOnce(async listener => {
      changed = listener
      return stopListening
    })
    vi.mocked(api.botsGetPeerRequest)
      .mockResolvedValueOnce({ phase: 'working', detail: 'Review started' })
      .mockResolvedValueOnce({ phase: 'reply_failed', detail: 'Source conversation is read-only' })
    const { unmount } = render(<McpActionReceipt receipt={{
      resource: 'bot-send', toBotName: 'Reviewer', purpose: 'handoff',
      delivery: 'queued', requestId: 'msg_peer_review', subject: 'Review the draft',
    }} />)
    expect(await screen.findByText('Review started')).toBeVisible()
    act(() => changed?.('msg_peer_review'))
    expect(await screen.findByText('Source conversation is read-only')).toBeVisible()
    unmount()
    expect(stopListening).toHaveBeenCalledOnce()
  })

  it('renders Bot avatar when sender Bot exists, falls back to icon for ordinary chats, and collapses long bodies', () => {
    setBotsSnapshotLocal({
      bots: [
        {
          ...sampleBot,
          id: 'bot_xiaod',
          slug: 'd',
          name: '小D',
          avatar: { kind: 'mascot', id: 'otter' },
          color: '#1d8f65',
        },
      ],
    })

    const shortReply = parseBotSystemTurnMessage(
      '[工作会话咨询回执 · 来自「小D」 (conv: `conv_xiaod`) (message: `msg_peer_question`)]\n对方已答复：\n<peer_bot_reply from="小D">\nonboarding-template.csv 精确字节数为 25 字节。\n</peer_bot_reply>',
    )!
    expect(shortReply.kind).toBe('work_reply')
    const openSource = vi.fn()
    const { container, rerender } = render(
      <BotSystemTurnCard turn={shortReply as Exclude<typeof shortReply, { kind: 'kickoff' }>} zh onOpenSourceConversation={openSource} />,
    )
    expect(screen.getByText('onboarding-template.csv 精确字节数为 25 字节。')).not.toBeVisible()
    fireEvent.click(screen.getByRole('button', { name: /消息来自.*小D/ }))
    expect(screen.getByText('onboarding-template.csv 精确字节数为 25 字节。')).toBeVisible()
    fireEvent.click(screen.getByRole('button', { name: '查看来源对话' }))
    expect(openSource).toHaveBeenCalledWith('conv_xiaod', 'msg_peer_question')
    expect(container.querySelector('.kv-bot-avatar-momo')).not.toBeNull()
    expect(screen.queryByTestId('bot-system-fallback-icon')).toBeNull()
    expect(screen.queryByRole('button', { name: '展开全文' })).toBeNull()

    const longBody = Array.from(
      { length: 10 },
      (_, idx) => `${idx + 1}. 保持一页，保留照片与现有视觉风格基调；不新造经历、公司、数字，原文没有的量化指标一律不加。`,
    ).join('\n')
    const convHandoff = parseBotSystemTurnMessage(
      `[工作会话协同请求 · 来自对话「当前可用bot有哪些」(conv: \`conv_work_1\`) · 类型：handoff · 主题：优化简历]\n正式移交：\n\n<peer_bot_message from="当前可用bot有哪些">\n${longBody}\n</peer_bot_message>`,
    )!
    rerender(
      <BotSystemTurnCard key="handoff" turn={convHandoff as Exclude<typeof convHandoff, { kind: 'kickoff' }>} zh />,
    )
    expect(container.querySelector('.kv-bot-avatar-momo')).toBeNull()
    expect(screen.getByTestId('bot-system-fallback-icon')).toBeVisible()
    const notice = screen.getByRole('button', { name: /消息来自对话.*任务移交/ })
    expect(notice).toHaveAttribute('aria-expanded', 'false')
    fireEvent.click(notice)
    expect(notice).toHaveAttribute('aria-expanded', 'true')
    expect(screen.getByText('优化简历')).toBeVisible()
    expect(screen.getByText(/10\. 保持一页/)).toBeVisible()

  })

  it('treats blank Bot Topic Chats as established runtime conversations so bot_id is never stripped on first send', () => {
    const blankBotTopic = {
      id: 'conv_topic_1',
      title: '新对话',
      bot_id: 'bot_1',
      messages: [],
      created_at: 1700000000,
      updated_at: 1700000000,
    } as unknown as Conversation
    expect(hasEstablishedRuntime(blankBotTopic)).toBe(true)
    expect(isPlainBlankConversation(blankBotTopic)).toBe(false)
  })

  it('confirms permanent removal of the Bot home and only deletes after acceptance', async () => {
    const confirm = vi.spyOn(window, 'confirm').mockReturnValueOnce(false).mockReturnValueOnce(true)
    try {
      render(<BotSettingsPanel botId={sampleBot.id} lang="zh" active />)
      const remove = screen.getByRole('button', { name: '删除此 Bot' })
      await act(async () => fireEvent.click(remove))
      expect(confirm).toHaveBeenCalledWith(expect.stringContaining('家目录及其文件'))
      expect(confirm).toHaveBeenCalledWith(expect.stringContaining('已写入工作对话的消息会随聊天保留'))
      expect(api.botsDelete).not.toHaveBeenCalled()
      await act(async () => fireEvent.click(remove))
      expect(api.botsDelete).toHaveBeenCalledWith(sampleBot.id)
    } finally {
      confirm.mockRestore()
    }
  })

  it('creates on the chosen device and never applies local knowledge or falls back on disconnect', async () => {
    const create = vi.spyOn(targetedCommands, 'createBotOnEnvironment')
      .mockResolvedValue({ bot: sampleBot, homeConversation: { id: 'new-home', title: 'Review' } })
    const onCreated = vi.fn()
    const hosts = ['Mac', 'Studio'].map(label => ({
      target: { kind: 'KivioLink' as const, environmentId: label, label }, enabled: true, profile: null,
    }))
    const view = (connected: boolean) => {
      const directory = {
        owner: 'Mac', hosts: connected ? hosts : hosts.slice(0, 1),
        runtime: getSharedEnvironmentRegistry().getSnapshot(), refresh: vi.fn(), catalog: [],
        devices: connected ? [{ environmentId: 'Studio', label: 'Studio', ready: true, online: true, loading: false,
          partial: false, tasks: [], pending: [], snapshot: null }] : [],
      }
      return <NewBotModal open onClose={vi.fn()} onCreated={onCreated} directory={directory} />
    }
    try {
      const { rerender } = render(view(true))
      fireEvent.change(screen.getByLabelText('Bot 名称'), { target: { value: 'Review' } })
      fireEvent.click(screen.getByRole('button', { name: '运行设备' }))
      fireEvent.click(await screen.findByRole('option', { name: 'Studio' }))
      expect(screen.getByText(/使用该设备的默认智能体/)).toBeTruthy()
      rerender(view(false))
      expect(screen.getByRole('button', { name: /创建/ })).toBeDisabled()
      fireEvent.submit(screen.getByLabelText('Bot 名称').closest('form')!)
      expect(create).not.toHaveBeenCalled()
      expect(api.botsCreate).not.toHaveBeenCalled()
      rerender(view(true))
      fireEvent.click(screen.getByRole('button', { name: /创建/ }))
      await waitFor(() => expect(onCreated).toHaveBeenCalledWith(expect.anything(), 'Studio'))
      expect(create).toHaveBeenCalledWith('Studio', expect.objectContaining({
        name: 'Review', runtime: expect.objectContaining({ followDefault: true }), knowledgeBaseIds: null,
      }))
      expect(api.botsCreate).not.toHaveBeenCalled()
    } finally {
      create.mockRestore()
    }
  })

  it('applies template in NewBotModal and submits botsCreate with skills & default-off schedules', async () => {
    vi.mocked(api.botsCreate).mockResolvedValueOnce({
      bot: sampleBot,
      homeConversation: {
        id: 'conv_home_1',
        title: '小管家',
        bot_id: 'bot_1',
        messages: [],
        created_at: 1700000000,
        updated_at: 1700000000,
        revision: 1,
      } as never,
    })

    const onCreated = vi.fn()
    render(<NewBotModal open onClose={vi.fn()} onCreated={onCreated} />)

    fireEvent.click(screen.getByRole('button', { name: /模板/ }))
    const tplButton = await screen.findByText('统筹日程、待办事项与信息跟进')
    fireEvent.click(tplButton)

    const useTplBtn = await screen.findByRole('button', { name: /使用此模板/ })
    fireEvent.click(useTplBtn)

    expect(screen.getByLabelText('Bot 名称')).toHaveValue('首席日常助理')
    expect(screen.getByText('daily-briefing')).toBeInTheDocument()
    expect(screen.getByText(/预置 1 项定时任务/)).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: /创建/ }))

    await waitFor(() => {
      expect(api.botsCreate).toHaveBeenCalledTimes(1)
    })
    expect(api.botsCreate).toHaveBeenCalledWith(
      expect.objectContaining({
        name: '首席日常助理',
        templateId: 'daily_chief',
        selectedSkills: ['daily-briefing'],
        includeSchedules: true,
        inheritGlobalL1: true,
      }),
    )
    expect(onCreated).toHaveBeenCalledTimes(1)
  })

  it('picks external CLI agent, permission, model and resets to chat default via unified popover in NewBotModal', async () => {
    vi.mocked(api.botsCreate).mockResolvedValueOnce({
      bot: sampleBot,
      homeConversation: {
        id: 'conv_home_1',
        title: '代码审查员',
        bot_id: 'bot_1',
        messages: [],
        created_at: 1700000000,
        updated_at: 1700000000,
        revision: 1,
      } as never,
    })

    render(<NewBotModal open onClose={vi.fn()} onCreated={vi.fn()} />)

    fireEvent.change(screen.getByLabelText('Bot 名称'), { target: { value: '代码审查员' } })

    const trigger = screen.getByRole('button', { name: '智能体' })
    expect(trigger).toHaveTextContent('聊天默认')

    // Open unified picker popover
    fireEvent.click(trigger)
    const chatDefaultItem = screen.getByRole('menuitemradio', { name: /聊天默认/ })
    expect(chatDefaultItem).toHaveAttribute('aria-checked', 'true')

    // Switch to Codex in the left agent rail (popover stays open)
    const codexTab = await screen.findByRole('radio', { name: 'Codex' })
    fireEvent.click(codexTab)
    expect(screen.getByRole('menuitemradio', { name: /聊天默认/ })).toHaveAttribute('aria-checked', 'false')

    // Choose a permission mode in the footer row
    const permBtn = screen.getByRole('button', { name: '权限' })
    fireEvent.click(permBtn)
    fireEvent.click(screen.getByRole('menuitemradio', { name: /计划 \(只读\)/ }))

    // Pick a probed model (closes popover)
    const miniBtn = await screen.findByRole('button', { name: 'GPT-5.4 Mini' })
    fireEvent.click(miniBtn)

    await waitFor(() => {
      expect(screen.queryByRole('menuitemradio', { name: /聊天默认/ })).not.toBeInTheDocument()
    })
    expect(trigger).toHaveTextContent('Codex')
    expect(trigger).toHaveTextContent('GPT-5.4 Mini')
    expect(trigger).toHaveTextContent('计划 (只读)')

    // Submit and verify runtime payload
    fireEvent.click(screen.getByRole('button', { name: /创建/ }))
    await waitFor(() => {
      expect(api.botsCreate).toHaveBeenCalledTimes(1)
    })
    expect(api.botsCreate).toHaveBeenCalledWith(
      expect.objectContaining({
        name: '代码审查员',
        runtime: expect.objectContaining({
          followDefault: false,
          agentRuntime: expect.objectContaining({
            kind: 'external',
            externalAgentId: 'codex',
            externalModel: 'gpt-5.4-mini',
            externalSandbox: 'plan',
          }),
        }),
      }),
    )
  })

  it('refreshes a stale decision card and submits the answer to the current question', async () => {
    const needsYouItem: BotItem = {
      uid: 'item_uid_1',
      number: 3,
      ownerBotId: 'bot_1',
      conversationId: 'conv_home_1',
      title: '确认周报分发范围',
      description: '',
      doneMeans: '完成发送',
      status: 'needs_you',
      question: {
        comment: '周报草稿已就绪，请拍板发送范围：',
        asks: [
          {
            id: 'scope',
            question: '发送给哪些团队？',
            options: ['仅核心组', '全员同步'],
            recommended: '仅核心组',
          },
        ],
      },
      version: 2,
      lastEventId: 5,
      lastActivityAt: 1700000050,
      createdAt: 1700000000,
      updatedAt: 1700000050,
      links: [],
    }
    vi.mocked(api.botsListItems).mockResolvedValue([needsYouItem])
    const currentQuestion = {
      ...needsYouItem,
      version: 3,
      question: { asks: [{ id: 'when', question: '哪天发送？', options: ['周五'] }] },
    }
    const answered = {
      ...needsYouItem,
      status: 'working' as const,
      question: null,
      version: 4,
    }
    vi.mocked(api.botsAnswerNeedsYou).mockImplementationOnce(async () => {
      vi.mocked(api.botsListItems).mockResolvedValue([currentQuestion])
      throw new Error('conflict: 事项已更新')
    }).mockImplementationOnce(async () => {
      vi.mocked(api.botsListItems).mockResolvedValue([answered])
      return answered
    })

    render(<BotItemsPanel botId="bot_1" active lang="zh" />)

    expect(await screen.findByText('确认周报分发范围')).toBeInTheDocument()
    // 点击推荐项必须选中该项（不会因默认预选而被反选成空对象）
    fireEvent.click(screen.getByRole('button', { name: /仅核心组/ }))
    fireEvent.change(screen.getByPlaceholderText(/补充说明/), {
      target: { value: '附带本周数据简表' },
    })

    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: /提交拍板并唤醒/ }))
    })

    expect(api.botsAnswerNeedsYou).toHaveBeenCalledWith(
      'bot_1',
      3,
      2,
      { scope: '仅核心组' },
      '附带本周数据简表',
      expect.stringMatching(/^ny_item_uid_1_v2_/),
    )
    expect(await screen.findByText('哪天发送？')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /提交拍板并唤醒/ })).toBeDisabled()
    fireEvent.click(screen.getByRole('button', { name: '周五' }))
    fireEvent.click(screen.getByRole('button', { name: /提交拍板并唤醒/ }))
    await waitFor(() => expect(screen.queryByText('哪天发送？')).not.toBeInTheDocument())
    expect(api.botsAnswerNeedsYou).toHaveBeenLastCalledWith(
      'bot_1', 3, 3, { when: '周五' }, null, expect.stringMatching(/^ny_item_uid_1_v3_/),
    )
  })

  it('saves SOUL.md with CAS signature and supports 1-click Undo in memory history', async () => {
    vi.mocked(api.botsReadHomeDoc).mockResolvedValue({
      content: '# 小管家\n\n负责统筹日常工作。\n',
      signature: 'sig_v1',
      lineCount: 3,
    })
    vi.mocked(api.botsWriteHomeDoc).mockResolvedValue({
      content: '# 小管家\n\n负责统筹日常工作与周报。\n',
      signature: 'sig_v2',
      lineCount: 3,
    })
    vi.mocked(api.botsListMemoryHistory).mockResolvedValue([
      {
        id: 'hist_1',
        botId: 'bot_1',
        actorKind: 'tidy_up',
        added: [{ line: '- 偏好亮色看板' }],
        removed: [{ line: '- 2026-01-01 临时待办' }],
        undoable: true,
        createdAt: 1700000200,
      },
    ])
    vi.mocked(api.botsUndoMemoryChange).mockResolvedValue({
      content: '- 偏好亮色看板\n- 2026-01-01 临时待办\n',
      signature: 'sig_mem_restored',
      lineCount: 2,
    })

    const ui = render(<BotSoulMemoryPanel botId="bot_1" active lang="zh" />)

    const editor = await screen.findByDisplayValue(/负责统筹日常工作/)
    fireEvent.change(editor, {
      target: { value: '# 小管家\n\n负责统筹日常工作与周报。\n' },
    })
    ui.rerender(<BotSoulMemoryPanel botId="bot_1" active={false} lang="zh" />)
    await act(async () => ui.rerender(<BotSoulMemoryPanel botId="bot_1" active lang="zh" />))
    expect(editor).toHaveValue('# 小管家\n\n负责统筹日常工作与周报。\n')
    fireEvent.click(screen.getByRole('button', { name: '记忆 MEMORY' }))
    await screen.findByDisplayValue(/负责统筹日常工作。/)
    fireEvent.click(screen.getByRole('button', { name: '灵魂 SOUL' }))
    expect(await screen.findByDisplayValue(/负责统筹日常工作与周报/)).toBeInTheDocument()
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: '保存' }))
    })

    expect(api.botsWriteHomeDoc).toHaveBeenCalledWith(
      'bot_1',
      'SOUL.md',
      '# 小管家\n\n负责统筹日常工作与周报。\n',
      'sig_v1',
    )

    fireEvent.click(screen.getByRole('button', { name: '变更历史' }))
    const undoBtn = await screen.findByRole('button', { name: /一键撤销/ })
    await act(async () => {
      fireEvent.click(undoBtn)
    })

    expect(api.botsUndoMemoryChange).toHaveBeenCalledWith('bot_1', 'hist_1')
  })

  it('keeps the name draft across snapshot refreshes and reloads it when switching bots', async () => {
    const bot2: BotSummary = {
      ...sampleBot,
      id: 'bot_2',
      name: '小助手',
      homeConversationId: 'conv_home_2',
    }
    const { rerender } = render(<BotSettingsPanel botId="bot_1" active lang="zh" />)

    fireEvent.change(screen.getByPlaceholderText('Bot 名称'), {
      target: { value: '改了一半的名字' },
    })

    // 模拟 bots-changed 快照刷新：同一 Bot 的新对象不应重置名称草稿
    act(() => {
      setBotsSnapshotLocal({ bots: [{ ...sampleBot, name: '服务端新名字' }] })
    })
    expect(screen.getByPlaceholderText('Bot 名称')).toHaveValue('改了一半的名字')

    act(() => {
      setBotsSnapshotLocal({ bots: [{ ...sampleBot, name: '服务端新名字' }, bot2] })
    })
    rerender(<BotSettingsPanel botId="bot_2" active lang="zh" />)

    await waitFor(() => {
      expect(screen.getByPlaceholderText('Bot 名称')).toHaveValue('小助手')
    })
  })

  it('navigates schedule links and ignores stale item lists after switching bots', async () => {
    const itemA: BotItem = {
      uid: 'item_uid_a',
      number: 7,
      ownerBotId: 'bot_1',
      conversationId: 'conv_home_1',
      title: 'A 事项',
      description: '',
      doneMeans: '',
      status: 'planned',
      question: null,
      version: 1,
      lastEventId: 1,
      lastActivityAt: 1700000050,
      createdAt: 1700000000,
      updatedAt: 1700000050,
      links: [],
    }
    const itemB: BotItem = {
      ...itemA,
      uid: 'item_uid_b',
      ownerBotId: 'bot_2',
      conversationId: 'conv_home_2',
      title: 'B 事项',
      links: [{ kind: 'schedule', ref: 'task_1', label: '每日 09:00 晨报', addedEventId: 2 }],
    }
    const bot2: BotSummary = {
      ...sampleBot,
      id: 'bot_2',
      name: '小助手',
      homeConversationId: 'conv_home_2',
    }

    let resolveBot1: (items: BotItem[]) => void = () => {}
    const pendingBot1 = new Promise<BotItem[]>((resolve) => {
      resolveBot1 = resolve
    })
    vi.mocked(api.botsListItems).mockImplementation((id: string) =>
      id === 'bot_1' ? pendingBot1 : Promise.resolve([itemB]),
    )
    vi.mocked(api.botsGetItemDetail).mockResolvedValue({ item: itemB, events: [] })

    const { rerender } = render(<BotItemsPanel botId="bot_1" active lang="zh" />)
    act(() => {
      setBotsSnapshotLocal({ bots: [sampleBot, bot2] })
    })
    rerender(<BotItemsPanel botId="bot_2" active lang="zh" />)

    expect(await screen.findByText('B 事项')).toBeInTheDocument()
    fireEvent.click(screen.getByText('B 事项'))

    expect(await screen.findByText('每日 09:00 晨报')).toBeInTheDocument()
    // 上游给定时任务关联补了跳转路由，因此这里是有目标可跳的按钮（不再是死按钮）。
    fireEvent.click(screen.getByRole('button', { name: /每日 09:00 晨报/ }))
    expect(window.location.hash).toBe('#chat/schedules/task_1')

    // 旧 Bot 的响应晚到，也不能覆盖当前 Bot 的列表
    await act(async () => {
      resolveBot1([itemA])
    })
    expect(screen.queryByText('A 事项')).toBeNull()
  })

  it('auto-reloads SOUL.md live when soulSignature advances and renders aligned item event kinds', async () => {
    vi.mocked(api.botsReadHomeDoc)
      .mockResolvedValueOnce({
        content: '# 小管家\n\n初始占位。\n',
        signature: 'sig_1',
        lineCount: 2,
      })
      .mockResolvedValueOnce({
        content: '# 小管家\n\n首轮建档自动更新后的正式职责。\n',
        signature: 'sig_2',
        lineCount: 2,
      })

    render(<BotSoulMemoryPanel botId="bot_1" active lang="zh" />)
    expect(await screen.findByDisplayValue(/初始占位/)).toBeInTheDocument()

    act(() => {
      setBotsSnapshotLocal({
        bots: [{ ...sampleBot, soulSignature: 'sig_2' }],
      })
    })
    expect(await screen.findByDisplayValue(/首轮建档自动更新后的正式职责/)).toBeInTheDocument()

    const workingItem: BotItem = {
      uid: 'item_uid_2',
      number: 7,
      ownerBotId: 'bot_1',
      conversationId: 'conv_home_1',
      title: '生成月度汇总报表',
      description: '读取 CSV 并输出图表',
      doneMeans: '生成 reports/monthly.png',
      status: 'working',
      version: 2,
      lastEventId: 12,
      lastActivityAt: 1700000300,
      createdAt: 1700000100,
      updatedAt: 1700000300,
      links: [{ kind: 'file', ref: 'reports/monthly.png', label: '月度图表', addedEventId: 11 }],
    }
    vi.mocked(api.botsListItems).mockResolvedValue([workingItem])
    vi.mocked(api.botsGetItemDetail).mockResolvedValue({
      item: workingItem,
      events: [
        {
          id: 12,
          itemUid: 'item_uid_2',
          actionGroupId: 12,
          kind: 'commented',
          actor: { kind: 'owner' },
          data: { resolvedLines: ['- 图表主题 -> 亮色清爽卡片'] },
          createdAt: 1700000300,
        },
        {
          id: 10,
          itemUid: 'item_uid_2',
          actionGroupId: 10,
          kind: 'made',
          actor: { kind: 'bot', name: '小管家' },
          data: { status: 'working' },
          createdAt: 1700000100,
        },
      ],
    })

    render(<BotItemsPanel botId="bot_1" active lang="zh" />)
    fireEvent.click(await screen.findByText('生成月度汇总报表'))
    expect(await screen.findByText(/你已完成拍板：- 图表主题 -> 亮色清爽卡片/)).toBeInTheDocument()
    expect(screen.getByText(/小管家创建事项 · 进行中/)).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '月度图表' }))
    expect(api.openLocalFile).toHaveBeenCalledWith('/tmp/bots/chief/reports/monthly.png')
  })

  it('aggregates Topic Chat scheduled tasks, Bot automations, and automation item links in BotItemsPanel', async () => {
    const autoLinkedItem: BotItem = {
      uid: 'item_uid_auto',
      number: 9,
      ownerBotId: 'bot_1',
      conversationId: 'conv_home_1',
      title: '等待巡检工作流跑完',
      description: '等待画布工作流输出巡检结果',
      doneMeans: '确认巡检报告无异常',
      status: 'waiting',
      waitSummary: '等待自动化巡检',
      version: 1,
      lastEventId: 15,
      lastActivityAt: 1700000400,
      createdAt: 1700000400,
      updatedAt: 1700000400,
      links: [{ kind: 'automation', ref: 'auto_inspect_1', label: '巡检工作流', addedEventId: 15 }],
    }
    vi.mocked(api.botsListItems).mockResolvedValue([autoLinkedItem])
    vi.mocked(api.botsGetItemDetail).mockResolvedValue({ item: autoLinkedItem, events: [] })
    const oldTopic: Conversation = {
      id: 'conv_topic_99', bot_id: 'bot_1', title: '专项巡检子话题', revision: 1,
      provider_id: '', model: '', messages: [], created_at: 1, updated_at: 2,
    }
    window.localStorage.setItem('kivio-chat-dev-conversations', JSON.stringify([
      ...Array.from({ length: 81 }, (_, index) => ({
        ...oldTopic, id: 'other_' + index, bot_id: 'bot_other', updated_at: index + 3,
      })),
      oldTopic,
    ]))
    vi.mocked(api.scheduledTasksSnapshot).mockResolvedValue({
      tasks: [
        {
          id: 'sched_topic_1',
          conversationId: 'conv_topic_99',
          name: '子话题每日复盘',
          prompt: '复盘',
          schedule: { kind: 'daily', hour: 18, minute: 0 },
          enabled: true,
          status: 'active',
          nextRunAt: null,
          lastRunAt: null,
          lastRunStatus: null,
          lastError: null,
          runCount: 0,
          source: 'user',
          createdAt: 1,
          updatedAt: 1,
        },
      ],
      liveRuns: [],
    })
    vi.mocked(api.automationList).mockResolvedValue([
      {
        id: 'auto_bot_bound',
        name: '早间值班工作流',
        enabled: true,
        triggerType: 'trigger.schedule',
        botIds: ['bot_1'],
        updatedAt: '2026-12-05T00:00:00Z',
      },
    ])

    render(<BotItemsPanel botId="bot_1" active lang="zh" />)
    const sectionBtn = await screen.findByRole('button', { name: /定时与自动化/ })
    await waitFor(() => {
      expect(sectionBtn).toHaveTextContent('2')
    })
    fireEvent.click(sectionBtn)
    expect(await screen.findByText('子话题每日复盘')).toBeInTheDocument()
    expect(screen.getByText('早间值班工作流')).toBeInTheDocument()

    fireEvent.click(screen.getByText('等待巡检工作流跑完'))
    fireEvent.click(await screen.findByRole('button', { name: '巡检工作流' }))
    expect(window.location.hash).toBe('#chat/automations/auto_inspect_1')
    render(<BotChatsPanel botId="bot_1" active currentConversationId={null} lang="zh" />)
    expect(await screen.findByRole('button', { name: '专项巡检子话题' })).toBeInTheDocument()
    expect(screen.getByText('子话题 · 1')).toBeInTheDocument()
  })

  it('clears unseen blue dot permanently after clicking a Bot and keeps all trailing status slots aligned in .kv-bot-row-meta', async () => {
    const botSchedule: BotSummary = {
      ...sampleBot,
      id: 'bot_sched',
      slug: 'inspector',
      name: '模型库巡检',
      avatar: { kind: 'mascot', id: 'sunbird' },
      color: '#e07b18',
      homeConversationId: 'conv_sched_home',
      needsYouCount: 0,
      workingCount: 0,
      unseenItemActivity: false,
    }
    const botWorking: BotSummary = {
      ...sampleBot,
      id: 'bot_work',
      slug: 'daily',
      name: '日常全能助理',
      avatar: { kind: 'mascot', id: 'seahorse' },
      color: '#1d6bf0',
      homeConversationId: 'conv_work_home',
      needsYouCount: 0,
      workingCount: 3,
      unseenItemActivity: false,
    }
    const botUnread: BotSummary = {
      ...sampleBot,
      id: 'bot_xiaod',
      slug: 'xiaod',
      name: '小D',
      avatar: { kind: 'mascot', id: 'otter' },
      color: '#1d8f65',
      homeConversationId: 'conv_xiaod_home',
      needsYouCount: 0,
      workingCount: 0,
      itemsSeenEventId: 2,
      itemsLastEventId: 8,
      unseenItemActivity: true,
    }
    setBotsSnapshotLocal({ bots: [botSchedule, botWorking, botUnread] })

    const onSelectConversation = vi.fn()
    const scheduleNames = new Map<string, string[]>([['conv_sched_home', ['每日巡检']]])
    const conversationsList = [
      {
        id: 'conv_xiaod_home',
        bot_id: 'bot_xiaod',
        title: '小D',
        preview: '',
        provider_id: '',
        model: '',
        message_count: 2,
        created_at: 1,
        updated_at: 2,
      },
      {
        id: 'conv_xiaod_topic',
        bot_id: 'bot_xiaod',
        title: '子话题跟进',
        preview: '',
        provider_id: '',
        model: '',
        message_count: 2,
        created_at: 1,
        updated_at: 3,
      },
    ]

    const baseProps = {
      lang: 'zh' as const,
      conversations: conversationsList,
      conversationPins: {},
      onSaveConversationPins: vi.fn(),
      scheduledTaskNamesByConversation: scheduleNames,
      onSelectConversation,
      onRenameConversation: vi.fn(async () => {}),
      onRegenerateConversationTitle: vi.fn(async () => {}),
      onTogglePinConversation: vi.fn(async () => {}),
      onArchiveConversation: vi.fn(async () => {}),
      onExportConversation: vi.fn(async () => {}),
      onDeleteConversation: vi.fn(async () => {}),
      onSidebarMutated: vi.fn(),
    }

    const { container, rerender } = render(
      <SidebarBotsSection {...baseProps} currentConversationId="conv_other" />,
    )

    // All 3 rows render their indicator inside `.kv-bot-row-meta` and `小D` shows the unread blue dot.
    const metaSlots = container.querySelectorAll('.kv-bot-row-meta')
    expect(metaSlots).toHaveLength(3)
    expect(metaSlots[1]).toHaveTextContent('3')
    expect(screen.getByLabelText('有新进展或回复')).toBeInTheDocument()

    // Clicking `小D` opens its Home Chat AND clears `unseenItemActivity` so switching back to `conv_other` does NOT bring the blue dot back!
    fireEvent.click(screen.getByRole('button', { name: '小D' }))
    expect(onSelectConversation).toHaveBeenCalledWith(
      'conv_xiaod_home',
      expect.objectContaining({ id: 'conv_xiaod_home' }),
      { project: null, set: null },
    )
    rerender(<SidebarBotsSection {...baseProps} currentConversationId="conv_xiaod_home" />)
    expect(screen.queryByLabelText('有新进展或回复')).not.toBeInTheDocument()

    rerender(<SidebarBotsSection {...baseProps} currentConversationId="conv_other" />)
    expect(screen.queryByLabelText('有新进展或回复')).not.toBeInTheDocument()

    // If a collapsed sub-topic receives an unread mark, `小D` shows the blue dot and clicking `小D` expands and opens that sub-topic!
    const topicMarks = new Map([['conv_xiaod_topic', 'unread' as const]])
    rerender(
      <SidebarBotsSection
        {...baseProps}
        currentConversationId="conv_other"
        conversationRunMarks={topicMarks}
      />,
    )
    expect(screen.getByLabelText('有新进展或回复')).toBeInTheDocument()

    onSelectConversation.mockClear()
    fireEvent.click(screen.getByRole('button', { name: '小D' }))
    expect(onSelectConversation).toHaveBeenCalledWith(
      'conv_xiaod_topic',
      expect.objectContaining({ id: 'conv_xiaod_topic' }),
      { project: null, set: null },
    )
  })

  it('renders compact Bots dock when collapsed with tight spacing, single expand/overflow toggle, numeric alert badge, and corner running dot', () => {
    const alertBot: BotSummary = {
      ...sampleBot,
      id: 'bot_alert',
      name: '豆团',
      homeConversationId: 'conv_alert',
      needsYouCount: 2,
      workingCount: 0,
      runningCount: 0,
    }
    const runningBot: BotSummary = {
      ...sampleBot,
      id: 'bot_run',
      name: '墨墨',
      homeConversationId: 'conv_run',
      needsYouCount: 0,
      workingCount: 1,
      runningCount: 1,
    }
    const idleBots: BotSummary[] = [1, 2, 3, 4, 5, 6].map((idx) => ({
      ...sampleBot,
      id: `bot_idle_${idx}`,
      name: `助手 ${idx}`,
      homeConversationId: `conv_idle_${idx}`,
      needsYouCount: 0,
      workingCount: 0,
      runningCount: 0,
    }))
    setBotsSnapshotLocal({ bots: [idleBots[0], runningBot, alertBot, ...idleBots.slice(1)] })

    const baseProps = {
      lang: 'zh' as const,
      conversations: [],
      conversationPins: {},
      onSaveConversationPins: vi.fn(),
      onSelectConversation: vi.fn(),
      onRenameConversation: vi.fn(async () => {}),
      onRegenerateConversationTitle: vi.fn(async () => {}),
      onTogglePinConversation: vi.fn(async () => {}),
      onArchiveConversation: vi.fn(async () => {}),
      onExportConversation: vi.fn(async () => {}),
      onDeleteConversation: vi.fn(async () => {}),
      onSidebarMutated: vi.fn(),
    }

    const { container } = render(<SidebarBotsSection {...baseProps} />)

    // Expanded running state uses the bottom-right green running dot on the avatar.
    const runningRow = screen.getByRole('button', { name: '墨墨' }).closest('.kv-bot-sidebar-row')
    expect(runningRow?.querySelector('.kv-bot-run-dot')).toBeInTheDocument()

    // Collapse into compact Bots dock: hides redundant "Bots" label and shows 22px avatars + merged overflow/expand button.
    fireEvent.click(screen.getByRole('button', { name: 'Bots' }))
    expect(screen.queryByRole('button', { name: 'Bots' })).not.toBeInTheDocument()

    const dockButtons = Array.from(container.querySelectorAll<HTMLButtonElement>('.kv-bot-dock-avatar'))
    expect(dockButtons).toHaveLength(6)

    const alertDockBtn = dockButtons.find((btn) => btn.getAttribute('aria-label') === '豆团')
    expect(alertDockBtn).toBeDefined()
    expect(alertDockBtn?.querySelector('.kv-bot-avatar-momo')).toHaveStyle({ height: '22px' })
    expect(alertDockBtn?.querySelector('.kv-bot-avatar-badge')).toHaveTextContent('2')

    const runDockBtn = dockButtons.find((btn) => btn.getAttribute('aria-label') === '墨墨')
    expect(runDockBtn).toBeDefined()
    expect(runDockBtn?.querySelector('.kv-bot-run-dot')).toBeInTheDocument()

    // 8 bots with default 6-slot fallback merges overflow into the single right-hand expand toggle ("+2").
    const overflowBtn = screen.getByRole('button', { name: '展开其余 2 位 Bots' })
    expect(overflowBtn).toHaveTextContent('+2')
    fireEvent.click(overflowBtn)
    expect(screen.getByRole('button', { name: 'Bots' })).toHaveAttribute('aria-expanded', 'true')

    // The same right-hand toggle switches in-place to collapse back to the dock.
    const collapseBtn = screen.getByRole('button', { name: '收起 Bots 列表' })
    expect(collapseBtn).toHaveAttribute('aria-expanded', 'true')
    fireEvent.click(collapseBtn)
    expect(screen.getByRole('button', { name: '展开其余 2 位 Bots' })).toHaveAttribute('aria-expanded', 'false')
  })

  it('mounts and updates knowledge bases in BotSettingsPanel and NewBotModal', async () => {
    vi.mocked(kbListLibraries).mockResolvedValue([
      {
        id: 'kb_product',
        name: '产品知识库',
        embeddingProviderId: 'openai',
        embeddingModel: 'text-embedding-3-small',
        embeddingDim: 1536,
        createdAt: 1,
        updatedAt: 2,
        docCount: 12,
        chunkCount: 140,
      },
      {
        id: 'kb_faq',
        name: '售后 FAQ',
        embeddingProviderId: 'openai',
        embeddingModel: 'text-embedding-3-small',
        embeddingDim: 1536,
        createdAt: 1,
        updatedAt: 2,
        docCount: 8,
        chunkCount: 64,
      },
    ])

    const botWithKb: BotSummary = {
      ...sampleBot,
      skillsPath: '/tmp/bots/chief/skills',
      exclusiveSkills: [
        {
          id: 'daily-briefing',
          name: 'daily-briefing',
          description: '按高信噪比格式输出每日重点简报卡',
          path: '/tmp/bots/chief/skills/daily-briefing/SKILL.md',
        },
      ],
      knowledgeBaseIds: ['kb_product', 'kb_deleted_stale'],
    }
    setBotsSnapshotLocal({ bots: [botWithKb] })
    vi.mocked(api.botsGetSnapshot).mockResolvedValue({ bots: [botWithKb] })
    vi.mocked(api.botsUpdate).mockResolvedValue({
      ...botWithKb,
      knowledgeBaseIds: ['kb_product', 'kb_faq'],
    })

    const { unmount } = render(<BotSettingsPanel botId="bot_1" active lang="zh" />)
    expect(await screen.findByText('按高信噪比格式输出每日重点简报卡')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: /daily-briefing/ }))
    expect(api.openLocalFile).toHaveBeenCalledWith('/tmp/bots/chief/skills/daily-briefing/SKILL.md')
    fireEvent.click(screen.getByRole('button', { name: /打开 skills 目录/ }))
    expect(api.openLocalFile).toHaveBeenCalledWith('/tmp/bots/chief/skills')

    const productToggle = await screen.findByRole('switch', { name: '挂载知识库 产品知识库' })
    const faqToggle = await screen.findByRole('switch', { name: '挂载知识库 售后 FAQ' })
    expect(productToggle).toHaveAttribute('aria-checked', 'true')
    expect(faqToggle).toHaveAttribute('aria-checked', 'false')

    fireEvent.click(faqToggle)
    await waitFor(() => {
      expect(api.botsUpdate).toHaveBeenCalledWith('bot_1', {
        knowledgeBaseIds: ['kb_product', 'kb_faq'],
      })
    })
    unmount()

    vi.mocked(api.botsCreate).mockResolvedValue({
      bot: { ...sampleBot, id: 'bot_new_kb', name: '客服专员', knowledgeBaseIds: ['kb_faq'] },
      homeConversation: { id: 'conv_new_kb', title: '客服专员', bot_id: 'bot_new_kb' },
    })
    const onCreated = vi.fn()
    render(<NewBotModal open onClose={() => {}} onCreated={onCreated} />)

    const createFaqToggle = await screen.findByRole('switch', { name: '挂载知识库 售后 FAQ' })
    fireEvent.click(createFaqToggle)
    fireEvent.change(screen.getByPlaceholderText('给它起个名字…'), {
      target: { value: '客服专员' },
    })
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: /创建/ }))
    })
    expect(api.botsCreate).toHaveBeenCalledWith(
      expect.objectContaining({
        name: '客服专员',
        knowledgeBaseIds: ['kb_faq'],
      }),
    )
    expect(onCreated).toHaveBeenCalledTimes(1)
  })

  it('persists SOUL.md drafts across unmount, confirms reload on dirty state, and supports explicit overwrite on disk_conflict', async () => {
    const confirmSpy = vi.spyOn(dialogQueue, 'confirmDialog')
    try {
      vi.mocked(api.botsReadHomeDoc)
        .mockResolvedValueOnce({ content: '# V1\n', signature: 'sig_v1', lineCount: 1 })
        .mockResolvedValueOnce({ content: '# V1\n', signature: 'sig_v1', lineCount: 1 })
        .mockResolvedValueOnce({ content: '# V2 from disk\n', signature: 'sig_v2', lineCount: 1 })
        .mockResolvedValueOnce({ content: '# V2 from disk\n', signature: 'sig_v2', lineCount: 1 })
      vi.mocked(api.botsWriteHomeDoc)
        .mockRejectedValueOnce(new Error('disk_conflict: file changed on disk'))
        .mockResolvedValueOnce({ content: '# My edited draft\n', signature: 'sig_v3', lineCount: 1 })

      const first = render(<BotSoulMemoryPanel botId="bot_1" active lang="zh" />)
      const editor = await screen.findByDisplayValue(/# V1/)
      fireEvent.change(editor, { target: { value: '# My edited draft\n' } })
      first.unmount()

      // Re-mounting after leaving Bot view preserves the unsaved draft keyed by environmentId + botId
      render(<BotSoulMemoryPanel botId="bot_1" active lang="zh" />)
      expect(await screen.findByDisplayValue(/# My edited draft/)).toBeInTheDocument()

      // Save triggers disk_conflict -> primary button switches to explicit "覆盖磁盘版本"
      await act(async () => {
        fireEvent.click(screen.getByRole('button', { name: '保存' }))
      })
      expect(await screen.findByRole('button', { name: '覆盖磁盘版本' })).toBeInTheDocument()

      // Clicking "加载最新" while dirty asks confirmDialog; cancelling keeps draft
      confirmSpy.mockResolvedValueOnce(false)
      await act(async () => {
        fireEvent.click(screen.getByRole('button', { name: '加载最新' }))
      })
      expect(confirmSpy).toHaveBeenCalledWith(expect.objectContaining({ danger: true }))
      expect(screen.getByDisplayValue(/# My edited draft/)).toBeInTheDocument()

      // Clicking "覆盖磁盘版本" confirms, refreshes latest disk signature (sig_v2), and writes with sig_v2
      confirmSpy.mockResolvedValueOnce(true)
      await act(async () => {
        fireEvent.click(screen.getByRole('button', { name: '覆盖磁盘版本' }))
      })
      await waitFor(() => {
        expect(api.botsWriteHomeDoc).toHaveBeenLastCalledWith(
          'bot_1',
          'SOUL.md',
          '# My edited draft\n',
          'sig_v2',
        )
      })
      expect(screen.queryByRole('button', { name: '覆盖磁盘版本' })).toBeNull()
    } finally {
      confirmSpy.mockRestore()
    }
  })

  it('resets nameDraftDirty after saving Bot name and preserves knowledgeBaseIds when kbListLibraries fails', async () => {
    const notifySpy = vi.spyOn(appNoticeStore, 'notifyError')
    try {
      const botWithKb: BotSummary = {
        ...sampleBot,
        name: '旧名字',
        knowledgeBaseIds: ['kb_existing_1', 'kb_existing_2'],
      }
      setBotsSnapshotLocal({ bots: [botWithKb] })
      vi.mocked(api.botsGetSnapshot).mockResolvedValue({ bots: [botWithKb] })
      vi.mocked(api.botsUpdate).mockResolvedValue({ ...botWithKb, name: '新名字' })
      vi.mocked(kbListLibraries).mockRejectedValueOnce(new Error('kb service offline'))

      render(<BotSettingsPanel botId="bot_1" active lang="zh" />)

      await waitFor(() => expect(notifySpy).toHaveBeenCalledWith('kb service offline'))
      // Mounted count must reflect existing bot.knowledgeBaseIds (2), NOT 0, and must NOT show "暂无知识库"
      expect(screen.getByText('已挂载 2')).toBeInTheDocument()
      expect(screen.queryByText(/暂无知识库/)).toBeNull()
      expect(screen.getByText(/读取知识库列表失败/)).toBeInTheDocument()

      // Save renamed bot -> nameDraftDirty resets so subsequent external rename updates the input
      const nameInput = screen.getByPlaceholderText('Bot 名称')
      fireEvent.change(nameInput, { target: { value: '新名字' } })
      await act(async () => {
        fireEvent.click(screen.getByRole('button', { name: '保存' }))
      })
      expect(api.botsUpdate).toHaveBeenCalledWith('bot_1', { name: '新名字' })

      act(() => {
        setBotsSnapshotLocal({ bots: [{ ...botWithKb, name: '另一端改的名字' }] })
      })
      expect(nameInput).toHaveValue('另一端改的名字')
    } finally {
      notifySpy.mockRestore()
    }
  })

  it('guards BotItemsPanel loadBotAuxData/loadDetail against stale responses and hides local open actions on Remote Web', async () => {
    const itemA: BotItem = {
      uid: 'uid_a',
      number: 1,
      ownerBotId: 'bot_1',
      conversationId: 'conv_home_1',
      title: '交付文档',
      description: '',
      doneMeans: '',
      status: 'working',
      version: 1,
      lastEventId: 1,
      lastActivityAt: 1700000000,
      createdAt: 1700000000,
      updatedAt: 1700000000,
      links: [{ kind: 'file', ref: 'reports/out.md', label: '结果文档', addedEventId: 1 }],
    }
    let resolveStaleDetail!: (value: { item: BotItem; events: [] }) => void
    vi.mocked(api.botsListItems).mockResolvedValue([itemA])
    vi.mocked(api.botsGetItemDetail)
      .mockImplementationOnce(() => new Promise((resolve) => { resolveStaleDetail = resolve }))
      .mockResolvedValueOnce({
        item: itemA,
        events: [{
          id: 99,
          itemUid: 'uid_a',
          actionGroupId: 99,
          kind: 'commented',
          actor: { kind: 'bot', name: '小管家' },
          data: { body: '最新详情事件' },
          createdAt: 1700000100,
        }],
      })
    let resolveStaleAux!: (value: ConversationListItem[]) => void
    const getBotConvsSpy = vi.spyOn(chatApi, 'getBotConversations')
      .mockImplementationOnce(() => new Promise((resolve) => { resolveStaleAux = resolve }))
      .mockResolvedValueOnce([])

    try {
      document.documentElement.dataset.remoteWeb = '1'
      const { rerender } = render(<BotItemsPanel botId="bot_1" active lang="zh" />)
      expect(await screen.findByText('交付文档')).toBeInTheDocument()

      // Remote Web hides "打开家目录" in More menu and renders file links without clickable openLocalFile button
      fireEvent.click(screen.getByRole('button', { name: '更多操作' }))
      expect(screen.queryByRole('menuitem', { name: '打开家目录' })).toBeNull()
      expect(screen.getByRole('menuitem', { name: '复制家目录路径' })).toBeInTheDocument()

      fireEvent.click(screen.getByText('交付文档'))
      expect(screen.queryByRole('button', { name: '结果文档' })).toBeNull()
      expect(screen.getByText('结果文档')).toBeInTheDocument()

      // Switch bots -> stale aux & detail promises resolving late must NOT leak into bot_2
      const bot2: BotSummary = { ...sampleBot, id: 'bot_2', name: '二号员工', homeConversationId: 'conv_home_2' }
      act(() => setBotsSnapshotLocal({ bots: [sampleBot, bot2] }))
      rerender(<BotItemsPanel botId="bot_2" active lang="zh" />)
      await act(async () => {
        resolveStaleDetail({ item: itemA, events: [] })
        resolveStaleAux([{ id: 'stale_topic', bot_id: 'bot_1', title: '旧子话题', preview: '', message_count: 0, revision: 1, provider_id: '', model: '', created_at: 1, updated_at: 1 }])
      })
      expect(getBotConvsSpy).toHaveBeenCalledTimes(2)
    } finally {
      getBotConvsSpy.mockRestore()
    }
  })
})
