import { describe, expect, it } from 'vitest'
import {
  applyMentionInsertion,
  blankUnaddressedSpans,
  computeGroupDraftAudience,
  detectActiveMentionQuery,
  formatGroupAudienceLabel,
  parseGroupCompactCommand,
  parseGroupMentions,
  prefixDraftWithMention,
  suggestGroupName,
  type GroupMemberOption,
} from './groupMentions'

const MEMBERS: GroupMemberOption[] = [
  { botId: 'bot_1', name: '墨墨', slug: 'momo' },
  { botId: 'bot_2', name: '墨墨Pro', slug: 'momo-pro' },
  { botId: 'bot_3', name: 'Reviewer', slug: 'reviewer' },
]

describe('groupMentions', () => {
  it('matches longest member name and CJK glued suffix without false positives', () => {
    expect(parseGroupMentions('@墨墨Pro帮我看下架构，然后@墨墨补测试', MEMBERS)).toEqual({
      everyone: false,
      botIds: ['bot_2', 'bot_1'],
    })
    expect(parseGroupMentions('联系 foo@reviewer.com 不应误触 @Reviewer!', MEMBERS)).toEqual({
      everyone: false,
      botIds: ['bot_3'],
    })
  })

  it('ignores mentions inside fenced code, inline code, quotes, blockquotes, quoted_room_history, and file paths', () => {
    const sample = [
      '<quoted_room_history>@墨墨</quoted_room_history>',
      '> @墨墨Pro 之前的引用',
      '请参考 `@Reviewer` 和 "@/Users/zmair/test.ts" 以及 “@墨墨”',
      '```ts',
      '// @everyone',
      '```',
      '@/src/index.ts',
    ].join('\n')
    expect(blankUnaddressedSpans(sample)).not.toContain('@墨墨')
    expect(parseGroupMentions(sample, MEMBERS)).toEqual({
      everyone: false,
      botIds: [],
    })
  })

  it('recognizes @everyone and Chinese @全体成员 / @所有人 aliases', () => {
    expect(parseGroupMentions('大家看下 @全体成员', MEMBERS).everyone).toBe(true)
    expect(parseGroupMentions('Hey @everyone!', MEMBERS).everyone).toBe(true)
  })

  it('resolves draft audience across reply modes and /compact', () => {
    const mentionsOnly = computeGroupDraftAudience('普通发言不点名', MEMBERS, { kind: 'mentions' })
    expect(mentionsOnly.botIds).toEqual([])
    expect(formatGroupAudienceLabel(mentionsOnly, MEMBERS, true)).toContain('仅记录发言')

    const defaultSingle = computeGroupDraftAudience('普通发言', MEMBERS, {
      kind: 'bot',
      botId: 'bot_3',
    })
    expect(defaultSingle.botIds).toEqual(['bot_3'])

    const compactAll = computeGroupDraftAudience('/compact 保留架构决策', MEMBERS, {
      kind: 'mentions',
    })
    expect(compactAll.isCompact).toBe(true)
    expect(compactAll.compactInstructions).toBe('保留架构决策')
    expect(compactAll.botIds).toEqual(['bot_1', 'bot_2', 'bot_3'])

    expect(parseGroupCompactCommand('/compactNow')).toEqual({
      isCompact: false,
      instructions: null,
    })
  })

  it('detects active @mention query at caret and inserts mention cleanly', () => {
    const text = '请 @墨 看一下'
    const query = detectActiveMentionQuery(text, 4)
    expect(query).toEqual({ start: 2, end: 4, query: '墨' })
    const inserted = applyMentionInsertion(text, query!, '墨墨Pro')
    expect(inserted.text).toBe('请 @墨墨Pro 看一下')
    expect(prefixDraftWithMention('帮我审查', 'Reviewer')).toBe('@Reviewer 帮我审查')
  })

  it('suggests concise group names from selected bots', () => {
    expect(suggestGroupName([{ name: '墨墨' }, { name: '方团' }], true)).toBe('墨墨 · 方团')
    expect(
      suggestGroupName(
        [{ name: '墨墨' }, { name: '方团' }, { name: '豆团' }, { name: '晴团' }],
        true,
      ),
    ).toBe('墨墨、方团 等 4 位')
  })
})
