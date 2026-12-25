import { describe, expect, it } from 'vitest'
import routeContract from './routeContract.json'
import { chatSettingsHash, getChatSettingsRoute } from './chatSettingsRoute'
import {
  chatRouteKind,
  decodeChatRouteId,
  decodeConversationRouteId,
  encodeChatRouteId,
  isRememberableChatRoute,
  isRestorableChatRoute,
  pathFromHash,
} from './routeCodec'
import {
  botGroupHash,
  getRouteBotGroup,
  isChatAssistantCenterPath,
  isChatAutomationsPath,
  isChatBotGroupsPath,
  isChatKnowledgeCenterPath,
  isChatMcpCenterPath,
  isChatNotesPath,
  isChatOnboardingRoute,
  isChatPluginCenterPath,
  isChatPopoutRoute,
  isChatSessionCenterPath,
  isChatSkillCenterPath,
} from './chatRoutes'

describe('chat route codec', () => {
  it.each(routeContract.cases)('matches the shared route contract: $name', (fixture) => {
    const path = pathFromHash(fixture.raw)
    expect(path).toBe(fixture.path)
    expect(chatRouteKind(path)).toBe(fixture.kind)
    expect(decodeConversationRouteId(path)).toBe(fixture.decodedConversationId)
    expect(isRememberableChatRoute(path)).toBe(fixture.rememberable)
    expect(isRestorableChatRoute(fixture.raw)).toBe(fixture.restorable)
  })

  it('decodes one route segment and contains malformed encoding', () => {
    expect(encodeChatRouteId('chat/popout/', 'a/b')).toBe('chat/popout/a%2Fb')
    expect(decodeChatRouteId('chat/', 'chat/a%2Fb')).toBe('a/b')
    expect(decodeChatRouteId('chat/', 'chat/a/b')).toBeNull()
    expect(decodeChatRouteId('chat/', 'chat/%E0%A4%A')).toBeNull()
  })

  it('opens Remote Access from its settings deep link', () => {
    const hash = '#chat/settings?tab=remote'
    expect(getChatSettingsRoute(hash)).toEqual({ tab: 'remote' })
    expect(chatSettingsHash({ tab: 'remote' })).toBe(hash)
  })

  it.each([
    ['chat/assistants/item', isChatAssistantCenterPath],
    ['chat/skill/item', isChatSkillCenterPath],
    ['chat/plugins/item', isChatPluginCenterPath],
    ['chat/sessions/item', isChatSessionCenterPath],
    ['chat/automations/item', isChatAutomationsPath],
    ['chat/mcp/item', isChatMcpCenterPath],
    ['chat/knowledge/item', isChatKnowledgeCenterPath],
    ['chat/notes/item', isChatNotesPath],
    ['chat/groups/bgr_1', isChatBotGroupsPath],
    ['chat/onboarding/item', isChatOnboardingRoute],
    ['chat/popout/item', isChatPopoutRoute],
  ] as const)('keeps the %s center wrapper behavior', (path, matches) => {
    expect(matches(path)).toBe(true)
    expect(matches('chat/conversation-1')).toBe(false)
  })

  it('encodes and parses bot group room and sub-thread hashes', () => {
    expect(botGroupHash('bgr_team')).toBe('#chat/groups/bgr_team')
    expect(botGroupHash('bgr_team', 'bgt_1')).toBe('#chat/groups/bgr_team/bgt_1')
    expect(getRouteBotGroup('chat/groups/bgr_team')).toEqual({
      groupId: 'bgr_team',
      threadId: null,
    })
    expect(getRouteBotGroup('chat/groups/bgr_team/bgt_1')).toEqual({
      groupId: 'bgr_team',
      threadId: 'bgt_1',
    })
  })
})
