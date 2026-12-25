import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { api } from '../../../api/tauri'
import type { BotGroupRoom, BotGroupTranscriptPage, BotSummary } from '../../../api/botContracts'
import { setBotsSnapshotLocal } from '../botsStore'
import { BotGroupRoomView } from './BotGroupRoomView'

vi.mock('../../../api/tauri', () => ({
  isTauriRuntime: () => true,
  api: {
    botGroupRoomPage: vi.fn(),
    botGroupRoomSend: vi.fn(),
    botGroupRoomStop: vi.fn(),
    botGroupRoomContinue: vi.fn(async () => {}),
    botGroupRoomUpdate: vi.fn(),
    botGroupRoomCreate: vi.fn(),
    botGroupRoomDelete: vi.fn(),
    botGroupRoomsReorder: vi.fn(),
    botGroupThreadCreate: vi.fn(),
    botGroupThreadRename: vi.fn(),
    botGroupThreadDelete: vi.fn(),
    onBotGroupRoomChanged: vi.fn(async () => () => {}),
    onBotsChanged: vi.fn(async () => () => {}),
    botsGetSnapshot: vi.fn(async () => ({ bots: [], groupRooms: [] })),
    botsOpenHomeChat: vi.fn(),
    chatConfirmToolCall: vi.fn(async () => {}),
    chatRespondSessionConsent: vi.fn(async () => {}),
  },
}))

vi.mock('../../../api/chatProtocol', () => ({
  subscribeChatProtocol: vi.fn(async () => () => {}),
  syncChatProtocol: vi.fn(async () => undefined),
}))

const BOTS: BotSummary[] = [
  {
    id: 'bot_a',
    name: '墨墨',
    slug: 'momo',
    avatar: { kind: 'mascot', id: 'seahorse' },
    color: '#1d6bf0',
    homePath: '/tmp/bot_a',
    homeConversationId: 'conv_home_a',
    soulSummary: '架构设计',
    paused: false,
    firstRun: false,
    tidyUp: { enabled: true, every: 'night', consecutiveFailures: 0 },
    itemsStaleDays: 7,
    sortOrder: 0,
    runtime: {
      followDefault: true,
      agentRuntime: { kind: 'builtin' },
    },
    inheritGlobalL1: false,
    knowledgeBaseIds: [],
    workingCount: 0,
    waitingCount: 0,
    needsYouCount: 0,
    runningCount: 0,
    itemsLastEventId: 0,
    itemsSeenEventId: 0,
    unseenItemActivity: false,
    createdAt: 1000,
    updatedAt: 1000,
  },
  {
    id: 'bot_b',
    name: '方团',
    slug: 'fangtuan',
    avatar: { kind: 'mascot', id: 'owl' },
    color: '#6d48e5',
    homePath: '/tmp/bot_b',
    homeConversationId: 'conv_home_b',
    soulSummary: '代码审查',
    paused: false,
    firstRun: false,
    tidyUp: { enabled: true, every: 'night', consecutiveFailures: 0 },
    itemsStaleDays: 7,
    sortOrder: 1,
    runtime: {
      followDefault: true,
      agentRuntime: { kind: 'builtin' },
    },
    inheritGlobalL1: false,
    knowledgeBaseIds: [],
    workingCount: 0,
    waitingCount: 0,
    needsYouCount: 0,
    runningCount: 0,
    itemsLastEventId: 0,
    itemsSeenEventId: 0,
    unseenItemActivity: false,
    createdAt: 1001,
    updatedAt: 1001,
  },
]

const ROOM: BotGroupRoom = {
  id: 'bgr_room1',
  name: '架构与审查群',
  revision: 3,
  sidebarOrder: 0,
  replyMode: { kind: 'all' },
  members: [
    { botId: 'bot_a', conversationId: 'conv_bgs_a', stoppedThroughSequence: 0 },
    { botId: 'bot_b', conversationId: 'conv_bgs_b', stoppedThroughSequence: 0 },
  ],
  threads: [
    {
      id: 'bgt_sub1',
      title: '性能优化专题',
      createdAt: 1500,
      members: [
        { botId: 'bot_a', conversationId: 'conv_bgs_sub_a', stoppedThroughSequence: 0 },
        { botId: 'bot_b', conversationId: 'conv_bgs_sub_b', stoppedThroughSequence: 0 },
      ],
    },
  ],
  createdAt: 1000,
  updatedAt: 2000,
}

const PAGE: BotGroupTranscriptPage = {
  room: ROOM,
  hasEarlier: false,
  messages: [
    {
      sequence: 1,
      id: 'bgm_1',
      groupId: 'bgr_room1',
      threadId: null,
      author: { kind: 'owner' },
      kind: { type: 'owner_post' },
      text: '大家一起评估一下新的群聊存储结构',
      rootRequestId: 'bgm_1',
      rootSequence: 1,
      hop: 0,
      createdAt: 2000,
      turns: [
        {
          operationId: 'bgt_op_1',
          messageId: 'bgm_1',
          botId: 'bot_a',
          botName: '墨墨',
          avatar: { kind: 'mascot', id: 'seahorse' },
          color: '#1d6bf0',
          conversationId: 'conv_bgs_a',
          status: 'completed',
          reply: '建议将群消息与成员席位回合拆表存储，请方团帮忙审查索引。',
          quiet: false,
          durationMs: 1200,
          createdAt: 2000,
          completedAt: 3200,
        },
        {
          operationId: 'bgt_op_2',
          messageId: 'bgm_1',
          botId: 'bot_b',
          botName: '方团',
          avatar: { kind: 'mascot', id: 'owl' },
          color: '#6d48e5',
          conversationId: 'conv_bgs_b',
          status: 'completed',
          reply: null,
          quiet: true,
          durationMs: 400,
          createdAt: 2000,
          completedAt: 2400,
        },
      ],
    },
    {
      sequence: 2,
      id: 'bgm_fuse_1',
      groupId: 'bgr_room1',
      threadId: null,
      author: { kind: 'bot', id: 'bot_a', name: '墨墨' },
      kind: {
        type: 'auto_hop_paused',
        from_bot_id: 'bot_a',
        from_bot_name: '墨墨',
        paused_bot_ids: ['bot_b'],
        paused_bot_names: ['方团'],
        hop_count: 6,
        resumed: false,
      },
      text: '',
      rootRequestId: 'bgm_1',
      rootSequence: 1,
      hop: 6,
      createdAt: 3500,
      turns: [],
    },
  ],
}

describe('BotGroupRoomView', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    window.location.hash = '#chat/groups/bgr_room1'
    setBotsSnapshotLocal({ bots: BOTS, groupRooms: [ROOM] })
    vi.mocked(api.botGroupRoomPage).mockResolvedValue(PAGE)
  })

  it('renders room messages, quiet NO_REPLY footnote, and 6-hop safety fuse continue button', async () => {
    render(
      <BotGroupRoomView
        lang="zh"
        sidebarCollapsed={false}
        onExpandSidebar={vi.fn()}
        onNewConversation={vi.fn()}
        onSelectConversation={vi.fn()}
      />,
    )

    expect(await screen.findByText('大家一起评估一下新的群聊存储结构')).toBeInTheDocument()
    expect(screen.getByText(/建议将群消息与成员席位回合拆表存储/)).toBeInTheDocument()
    // Quiet NO_REPLY turn renders compact acknowledgement instead of empty bubble
    expect(screen.getByText('方团 已阅 · 无需补充')).toBeInTheDocument()

    // 6-hop safety fuse card & Continue action
    const continueBtn = screen.getByRole('button', { name: '继续协作' })
    fireEvent.click(continueBtn)
    await waitFor(() => {
      expect(api.botGroupRoomContinue).toHaveBeenCalledWith('bgr_room1', 'bgm_fuse_1')
    })
  })

  it('sends a new group message with revision and optimistic append', async () => {
    vi.mocked(api.botGroupRoomSend).mockResolvedValue({
      sequence: 3,
      id: 'bgm_new',
      groupId: 'bgr_room1',
      threadId: null,
      author: { kind: 'owner' },
      kind: { type: 'owner_post' },
      text: '@方团 请重点检查外键级联删除',
      rootRequestId: 'bgm_new',
      rootSequence: 3,
      hop: 0,
      createdAt: 4000,
      turns: [],
    })

    render(
      <BotGroupRoomView
        lang="zh"
        sidebarCollapsed={false}
        onExpandSidebar={vi.fn()}
        onNewConversation={vi.fn()}
        onSelectConversation={vi.fn()}
      />,
    )

    await screen.findByText('大家一起评估一下新的群聊存储结构')

    const textarea = screen.getByPlaceholderText(/在「架构与审查群」发消息/)
    fireEvent.change(textarea, { target: { value: '@方团 请重点检查外键级联删除' } })
    fireEvent.click(screen.getByRole('button', { name: '发送' }))

    await waitFor(() => {
      expect(api.botGroupRoomSend).toHaveBeenCalledWith(
        expect.objectContaining({
          groupId: 'bgr_room1',
          threadId: null,
          revision: 3,
          text: '@方团 请重点检查外键级联删除',
        }),
      )
    })
  })
})
