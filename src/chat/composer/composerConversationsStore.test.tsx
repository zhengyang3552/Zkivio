import { fireEvent } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { render } from '../../test/renderWithNotices'
import {
  clearComposerConversationsLocal,
  findConversationMentions,
  formatComposerConversationMention,
  normalizeConversationMentionsForMarkdown,
  parseConversationMentionRef,
  prettifyConversationMentions,
  setComposerConversationsLocal,
} from './composerConversationsStore'
import { conversationTitleSource } from '../conversationTitle'
import { OpenDelegatedConversation } from '../subagents/delegation'
import { MessageBubble } from '../MessageBubble'
import type { ChatMessage } from '../types'

describe('composerConversationsStore & conversation mentions', () => {
  beforeEach(() => {
    clearComposerConversationsLocal()
  })

  it('formats, parses, prettifies, and normalizes conversation mentions while ignoring code spans and emails', () => {
    const token = formatComposerConversationMention('conv_abc-123', '排查 [登录] 报错\n第二行')
    expect(token).toBe('@[排查 （登录） 报错 第二行](chat:conv_abc-123)')
    expect(parseConversationMentionRef(token)).toEqual({
      conversationId: 'conv_abc-123',
      title: '排查 （登录） 报错 第二行',
    })

    const input = `结合 ${token}，跳过 \`@[代码](chat:conv_code)\` 和 foo@[email](chat:conv_mail)`
    const matches = findConversationMentions(input)
    expect(matches).toHaveLength(1)
    expect(matches[0]?.conversationId).toBe('conv_abc-123')

    expect(prettifyConversationMentions(input)).toContain('@排查 （登录） 报错 第二行')
    expect(prettifyConversationMentions(input)).not.toContain('chat:conv_abc-123')
    expect(conversationTitleSource(`参考 @[架构评审](chat:conv_1) 继续`)).toBe('参考 @架构评审 继续')

    const md = normalizeConversationMentionsForMarkdown('查看 @[架构评审](chat:conv_1)\n```\n@[代码内](chat:conv_2)\n```')
    expect(md).toBe('查看 `@[架构评审](chat:conv_1)`\n```\n@[代码内](chat:conv_2)\n```')
  })

  it('renders clickable conversation mention chips in user messages and refreshes live titles from cache', () => {
    setComposerConversationsLocal([
      { id: 'conv_arch', title: '架构评审（最终版）', updatedAt: 100 },
    ])
    const openConversation = vi.fn()
    const message: ChatMessage = {
      id: 'msg_u1',
      role: 'user',
      content: '请结合 @[架构评审](chat:conv_arch) 和 @[已删对话](chat:conv_deleted) 输出结论',
      timestamp: 100,
    }

    const { container } = render(
      <OpenDelegatedConversation.Provider value={openConversation}>
        <MessageBubble message={message} conversationId="conv_main" />
      </OpenDelegatedConversation.Provider>,
    )

    const liveBtn = container.querySelector('button[data-conversation-mention="conv_arch"]')
    expect(liveBtn).not.toBeNull()
    expect(liveBtn).toHaveTextContent('架构评审（最终版）')
    fireEvent.click(liveBtn!)
    expect(openConversation).toHaveBeenCalledWith('conv_arch')

    const fallbackBtn = container.querySelector('button[data-conversation-mention="conv_deleted"]')
    expect(fallbackBtn).not.toBeNull()
    expect(fallbackBtn).toHaveTextContent('已删对话')
  })
})
