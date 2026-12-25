import { afterEach, expect, it, vi } from 'vitest'
import { createConversationWarmCache, createConversationWindowStore } from './conversationWarmCache'
import type { ChatHistoryCursor } from '../generated/chatProtocol'
import type { Conversation } from './types'

const windowFor = (id: string): Conversation => ({
  id, revision: 1, title: id, provider_id: '', model: '', history_start: 0, history_source: 'first',
  messages: [], created_at: 1, updated_at: 1,
})

const replayCurrent = async (_id: string, after?: ChatHistoryCursor) => ({
  conversationRevision: after?.revision ?? null, historyReplay: after ? { after, through: after, patches: [] } : undefined,
})

afterEach(() => vi.useRealTimers())

it('evicts older windows above four entries and expires the remainder after five idle minutes', async () => {
  vi.useFakeTimers()
  const cache = createConversationWarmCache(async id => windowFor(id))
  const ids = Array.from({ length: 40 }, (_, i) => String(i))
  for (const id of ids) cache.remember(windowFor(id))
  vi.advanceTimersByTime(60_000)
  const resume = vi.fn(replayCurrent)
  const display = vi.fn()
  const results = await Promise.all(ids.map(id => cache.get(id, resume, display)))
  expect(results.flatMap(window => window ? [window.id] : [])).toEqual(['36', '37', '38', '39'])
  vi.advanceTimersByTime(240_000)
  expect(await cache.get('39', resume, display)).toBeNull()
  expect(display).toHaveBeenCalledTimes(4)
  expect(resume).toHaveBeenCalledTimes(4)
  expect(vi.getTimerCount()).toBe(0)
})

it('shows a completed send immediately and retains only its bounded window after projection', async () => {
  const full = { ...windowFor('a'), history_start: undefined, revision: 2 }
  const bounded = { ...windowFor('a'), history_start: 55, revision: 2 }
  let supply!: (window: Conversation) => void
  const read = vi.fn(() => new Promise<Conversation>(resolve => { supply = resolve }))
  const cache = createConversationWarmCache(read)
  cache.remember(full, 'anchored-message')
  const display = vi.fn()
  const restoring = cache.get('a', replayCurrent, display)
  expect(display).toHaveBeenCalledWith(full)
  expect(read).toHaveBeenCalledWith('a', 'anchored-message')
  supply(bounded)
  expect(await restoring).toBe(bounded)
  cache.clear()
})

it.each([
  { limit: 'entry count', length: 0, kept: 'E' },
  { limit: 'byte budget', length: 7 * 1024 * 1024, kept: 'B' },
])('protects the selected window when parking another reaches the $limit', async ({ length, kept }) => {
  const cache = createConversationWarmCache(async id => windowFor(id))
  const window = (id: string): Conversation => ({ ...windowFor(id), messages: [
    { id: 'reply', role: 'assistant', content: 'x'.repeat(length), timestamp: 1 },
  ] })
  cache.remember(window('A'))
  for (const id of ['B', 'C', 'D']) cache.remember(windowFor(id))
  const outgoing = window('E')
  const restored = await cache.get('A', replayCurrent, () => cache.remember(outgoing))
  expect(restored?.id).toBe('A')
  const parked = await cache.get('E', replayCurrent, () => {})
  const oldestIdle = await cache.get('B', replayCurrent, () => {})
  expect([parked?.id, oldestIdle?.id].filter(Boolean)).toEqual([kept])
  cache.clear()
})

it('projects an oversized full history and restores only the bounded window', async () => {
  const bounded = windowFor('large')
  const full: Conversation = { ...bounded, history_start: undefined, messages: [
    { id: 'old', role: 'assistant', content: 'x'.repeat(13 * 1024 * 1024), timestamp: 1 },
  ] }
  let supply!: (window: Conversation) => void
  const read = vi.fn(() => new Promise<Conversation>(resolve => { supply = resolve }))
  const cache = createConversationWarmCache(read)
  cache.remember(full, 'reading-position')
  const display = vi.fn()
  const restoring = cache.get(full.id, replayCurrent, display)
  expect(read).toHaveBeenCalledWith(full.id, 'reading-position')
  expect(display).not.toHaveBeenCalled()
  supply(bounded)
  expect(await restoring).toBe(bounded)
  expect(display.mock.calls).toEqual([[bounded]])
  expect(await cache.get(full.id, replayCurrent, display)).toBe(bounded)
  cache.clear()
})

it('refetches when a run settles during replay even with an unchanged durable revision', async () => {
  const cache = createConversationWarmCache(async id => windowFor(id))
  let running = true
  cache.remember(windowFor('run'), undefined, () => running)
  expect(await cache.get('run', async (id, after) => { running = false; return replayCurrent(id, after) }, () => {})).toBeNull()
  cache.clear()
})

it('replays contiguous metadata updates on the retained rows and reloads a broken chain', async () => {
  const read = vi.fn(async id => windowFor(id))
  const cache = createConversationWarmCache(read)
  const window = windowFor('a')
  cache.remember(window)
  const after = { revision: 1, source: 'first' }
  const through = { revision: 3, source: 'third' }
  const todo = { updatedAt: 20, items: [] }
  const patches = [
    { revision: 2, updatedAt: 10, events: [{ type: 'title_updated' as const, title: 'New title' }] },
    { revision: 3, updatedAt: 20, events: [{ type: 'todo_updated' as const, todoState: todo }] },
  ]
  const updated = await cache.get('a', async () => ({ conversationRevision: 3, historyReplay: { after, through, patches } }), () => {})
  expect(updated).toMatchObject({ revision: 3, title: 'New title', updated_at: 20, agent_todo_state: todo, history_source: 'third' })
  expect(updated?.messages).toBe(window.messages)
  expect(read).not.toHaveBeenCalled()
  const gap = await cache.get('a', async () => ({ conversationRevision: 3, historyReplay: { after, through, patches: patches.slice(1) } }), () => {})
  expect(gap).toBeNull()
  cache.clear()
})

it('bounds the combined payload including nested tool arguments and rejects a single oversized entry', async () => {
  const cache = createConversationWarmCache(async id => windowFor(id))
  const remember = (id: string, length: number) => cache.remember({ ...windowFor(id), messages: [{
    id: 'answer', role: 'assistant', content: '', timestamp: 1,
    tool_calls: [{ id: 'tool', name: 'read', arguments: { payload: 'x'.repeat(length) } }],
  }] })
  const display = vi.fn()
  remember('first', 7 * 1024 * 1024)
  remember('second', 7 * 1024 * 1024)
  expect((await cache.get('first', replayCurrent, display))?.id).toBeUndefined()
  expect((await cache.get('second', replayCurrent, display))?.id).toBe('second')
  remember('oversized', 13 * 1024 * 1024)
  expect((await cache.get('oversized', replayCurrent, display))?.id).toBeUndefined()
  cache.clear()
})

it('restores only a bounded, settled window from the same live session', async () => {
  const windows = createConversationWindowStore()
  const read = vi.fn(async (id: string) => windowFor(id))
  const mac = windows.forEditor(1, read)
  const win = windows.forEditor(2, read)
  const display = vi.fn()
  mac.retire(windowFor('same-id'))
  expect(await win.get('same-id', replayCurrent, display)).toBeNull()
  win.remember(windowFor('running'), undefined, () => true)
  win.retire({ ...windowFor('full'), history_start: undefined })
  expect(read).not.toHaveBeenCalled()
  expect(await win.get('running', replayCurrent, display)).toBeNull()
  expect(await win.get('full', replayCurrent, display)).toBeNull()
  expect(display).not.toHaveBeenCalled()
  const resume = vi.fn(replayCurrent)
  const result = windows.forEditor(1, read).get('same-id', resume, display)
  expect(display).toHaveBeenCalledWith(windowFor('same-id'))
  expect((await result)?.id).toBe('same-id')
  expect(resume).toHaveBeenCalledWith('same-id', { source: 'first', revision: 1 })
  windows.clear()
})

it('reserves the selected device’s bytes when parking a different host with the same id', async () => {
  const windows = createConversationWindowStore()
  const mac = windows.forEditor(1, async id => windowFor(id))
  const win = windows.forEditor(2, async id => windowFor(id))
  const large = { ...windowFor('same'), title: 'x'.repeat(7 * 1024 * 1024) }
  mac.remember(windowFor('small'))
  mac.remember(large)
  const selected = await mac.get('same', replayCurrent, () => win.remember({ ...large }))
  expect(selected?.id).toBe('same')
  expect(await win.get('same', replayCurrent, vi.fn())).toBeNull()
  expect((await mac.get('small', replayCurrent, vi.fn()))?.id).toBe('small')
  windows.clear()
})

it('shares four slots across 100 changes of editor and releases all timers', async () => {
  vi.useFakeTimers()
  const windows = createConversationWindowStore()
  const read = vi.fn(async (id: string) => windowFor(id))
  for (let index = 0; index < 100; index++) {
    const scope = 1 + index % 2
    const editor = windows.forEditor(scope, read)
    editor.retire(windowFor(String(index)))
    expect(vi.getTimerCount()).toBeLessThanOrEqual(4)
  }
  const shown = vi.fn()
  for (let index = 0; index < 100; index++) {
    const editor = windows.forEditor(1 + index % 2, read)
    await editor.get(String(index), replayCurrent, shown)
  }
  expect(shown.mock.calls.map(([window]) => window.id)).toEqual(['96', '97', '98', '99'])
  expect(read).not.toHaveBeenCalled()
  windows.clear()
  expect(vi.getTimerCount()).toBe(0)
})

it.each([50, 150, 300])('previews the right host before a simulated %i ms resume', async delay => {
  vi.useFakeTimers()
  const windows = createConversationWindowStore()
  const read = vi.fn(async (id: string) => windowFor(id))
  const mac = windows.forEditor(1, read)
  const win = windows.forEditor(2, read)
  mac.retire({ ...windowFor('same'), title: 'Mac' })
  win.retire({ ...windowFor('same'), title: 'Win' })
  const shown = vi.fn()
  let confirmed = false
  const restoring = windows.forEditor(2, read).get('same', async (id, after) => {
    await new Promise(resolve => setTimeout(resolve, delay))
    confirmed = true
    return replayCurrent(id, after)
  }, shown)
  expect(shown).toHaveBeenCalledWith(expect.objectContaining({ title: 'Win' }))
  expect(confirmed).toBe(false)
  await vi.advanceTimersByTimeAsync(delay)
  expect((await restoring)?.title).toBe('Win')
  expect(confirmed).toBe(true)
  windows.clear()
})
