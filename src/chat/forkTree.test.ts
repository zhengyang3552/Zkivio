import { describe, expect, it } from 'vitest'
import {
  buildForkGroups,
  flattenForkGroups,
  forkParentId,
  orderForkedGroupConversations,
  orderForkedRecentConversations,
} from './forkTree'
import type { ConversationListItem } from './types'

function conv(overrides: Partial<ConversationListItem> & { id: string }): ConversationListItem {
  return {
    title: overrides.id,
    preview: '',
    provider_id: 'openai',
    model: 'gpt-4o',
    message_count: 2,
    created_at: 100,
    updated_at: 100,
    ...overrides,
  }
}

describe('forkTree', () => {
  it('reads snake_case and camelCase parent ids safely', () => {
    expect(forkParentId(conv({ id: 'b', forked_from: { conversation_id: 'a', title: 'A' } }))).toBe('a')
    expect(forkParentId(conv({ id: 'b', forkedFrom: { conversationId: 'a', title: 'A' } }))).toBe('a')
    expect(forkParentId(conv({ id: 'a' }))).toBeNull()
  })

  it('flattens multi-level fork chains into a single level under the highest visible ancestor', () => {
    const a = conv({ id: 'a', updated_at: 100 })
    const b = conv({ id: 'b', updated_at: 200, forked_from: { conversation_id: 'a', title: 'A' } })
    const c = conv({ id: 'c', updated_at: 300, forked_from: { conversation_id: 'b', title: 'B' } })

    const groups = buildForkGroups([c, b, a])
    expect(groups).toHaveLength(1)
    expect(groups[0].root.id).toBe('a')
    expect(groups[0].children.map((item) => item.id)).toEqual(['c', 'b'])
    expect(groups[0].effectiveUpdatedAt).toBe(300)
  })

  it('keeps orphan forks at top level when their parent is absent from the scope', () => {
    const orphan = conv({ id: 'b', updated_at: 200, forked_from: { conversation_id: 'deleted', title: 'Gone' } })
    const other = conv({ id: 'x', updated_at: 150 })

    const groups = buildForkGroups([orphan, other])
    expect(groups.map((g) => g.root.id)).toEqual(['b', 'x'])
    expect(groups[0].children).toEqual([])
  })

  it('keeps a pinned fork at top level when its ancestor is unpinned, and nests its children under it', () => {
    const a = conv({ id: 'a', updated_at: 100, pinned: false })
    const b = conv({ id: 'b', updated_at: 200, pinned: true, forked_from: { conversation_id: 'a', title: 'A' } })
    const c = conv({ id: 'c', updated_at: 300, pinned: false, forked_from: { conversation_id: 'b', title: 'B' } })

    const groups = buildForkGroups([b, c, a])
    expect(groups.map((g) => g.root.id)).toEqual(['b', 'a'])
    expect(groups[0].children.map((item) => item.id)).toEqual(['c'])
    expect(groups[1].children).toEqual([])
  })

  it('handles cyclic forked_from references safely without infinite recursion', () => {
    const a = conv({ id: 'a', updated_at: 100, forked_from: { conversation_id: 'b', title: 'B' } })
    const b = conv({ id: 'b', updated_at: 200, forked_from: { conversation_id: 'a', title: 'A' } })

    const groups = buildForkGroups([a, b])
    expect(groups.length).toBeGreaterThan(0)
  })

  it('bubbles a parent up in Recent when a forked child has newer activity', () => {
    const oldParent = conv({ id: 'parent', updated_at: 100 })
    const midChat = conv({ id: 'mid', updated_at: 250 })
    const freshFork = conv({
      id: 'fork',
      updated_at: 500,
      forked_from: { conversation_id: 'parent', title: 'Parent' },
    })

    const groups = orderForkedRecentConversations([oldParent, midChat, freshFork])
    expect(groups.map((g) => g.root.id)).toEqual(['parent', 'mid'])
    expect(groups[0].children.map((item) => item.id)).toEqual(['fork'])
    expect(flattenForkGroups(groups).map((item) => item.id)).toEqual(['parent', 'fork', 'mid'])
  })

  it('orders project/set top-level groups with manual pins and effective branch recency', () => {
    const parent = conv({ id: 'parent', updated_at: 100 })
    const fork1 = conv({ id: 'fork1', updated_at: 400, forked_from: { conversation_id: 'parent', title: 'P' } })
    const fork2 = conv({ id: 'fork2', updated_at: 350, forked_from: { conversation_id: 'parent', title: 'P' } })
    const second = conv({ id: 'second', updated_at: 300 })
    const pinnedRow = conv({ id: 'pinnedRow', updated_at: 50 })

    const groups = orderForkedGroupConversations(
      [parent, fork1, fork2, second, pinnedRow],
      [{ id: 'pinnedRow', row: 0 }],
    )
    expect(groups.map((g) => g.root.id)).toEqual(['pinnedRow', 'parent', 'second'])
    expect(groups[1].children.map((item) => item.id)).toEqual(['fork1', 'fork2'])
  })
})
