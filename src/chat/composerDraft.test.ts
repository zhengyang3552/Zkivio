import { afterEach, describe, expect, it, vi } from 'vitest'
import { readClientCache, resetClientCacheDbForTests, writeClientCache } from '../utils/clientCacheDb'
import {
  beginComposerDraftOperation,
  draftKey,
  flushComposerDraftPersistence,
  getComposerDraft,
  hydrateComposerDrafts,
  migrateComposerDraft,
  migrateNewChatDraft,
  resetComposerDraftsForTests,
  setComposerDraft,
  subscribeComposerDraft,
} from './composerDraft'

const NEW = draftKey(undefined)

afterEach(() => {
  resetComposerDraftsForTests()
  resetClientCacheDbForTests()
  vi.useRealTimers()
})

describe('composerDraft', () => {
  it('scopes new chats by device and target kind while preserving existing conversation keys', () => {
    const a = { environmentId: 'A', revision: 0, primaryLocal: false }
    const b = { ...a, environmentId: 'B' }
    const variants = [{}, { projectId: 'same' }, { setId: 'same' }, { botId: 'same' }]
    const keys = [a, b].flatMap(view => variants.map(target => draftKey(null, view, target)))
    expect(new Set(keys).size).toBe(8)
    expect(draftKey('saved', a, variants[1])).toBe(draftKey('saved', a))
  })

  it('新建对话回退到固定 key', () => {
    expect(draftKey(null)).toBe(draftKey(undefined))
    expect(draftKey('c1')).toBe('c1')
  })

  it('存取往返 + 空草稿删除', () => {
    const k = draftKey('c1')
    setComposerDraft(k, { input: 'hi', quotes: [], attachments: [] })
    expect(getComposerDraft(k)?.input).toBe('hi')
    // 全空 => 从 store 移除，避免留空壳
    setComposerDraft(k, { input: '', quotes: [], attachments: [] })
    expect(getComposerDraft(k)).toBeUndefined()
  })

  describe('migrateNewChatDraft', () => {
    it('落库拿到 id：草稿搬到真 id，占位键腾空', () => {
      setComposerDraft(NEW, { input: '还没发的字', quotes: [], attachments: [] })
      expect(migrateNewChatDraft(NEW, 'c2')).toBe(true)
      expect(getComposerDraft('c2')?.input).toBe('还没发的字')
      // 必须搬走而不是拷贝，否则下次新建对话会捡到这条已归属别人的草稿
      expect(getComposerDraft(NEW)).toBeUndefined()
    })

    it('目标键已有自己的草稿时不覆盖', () => {
      setComposerDraft(NEW, { input: 'new', quotes: [], attachments: [] })
      setComposerDraft('c3', { input: '它自己的', quotes: [], attachments: [] })
      expect(migrateNewChatDraft(NEW, 'c3')).toBe(false)
      expect(getComposerDraft('c3')?.input).toBe('它自己的')
      setComposerDraft(NEW, { input: '', quotes: [], attachments: [] })
    })

    it('真会话之间切换不搬（否则会把陈旧的新建草稿灌进别的会话）', () => {
      setComposerDraft(NEW, { input: '残留', quotes: [], attachments: [] })
      expect(migrateNewChatDraft('c4', 'c5')).toBe(false)
      expect(getComposerDraft('c5')).toBeUndefined()
      setComposerDraft(NEW, { input: '', quotes: [], attachments: [] })
    })

    it('没有草稿可搬时返回 false，让调用方走正常回填', () => {
      expect(migrateNewChatDraft(NEW, 'c6')).toBe(false)
    })
  })

  describe('persistence', () => {
    it('debounces persistence of text, quotes, and botDirectReply while excluding attachments', async () => {
      vi.useFakeTimers()
      const key = draftKey('conv-persist', { environmentId: 'env-1', revision: 0, primaryLocal: false })
      setComposerDraft(key, {
        input: 'draft text',
        quotes: ['quoted snippet'],
        attachments: [{ id: 'a1', type: 'image', name: 'temp.png', path: '/tmp/gc-me.png' }],
        attachmentError: 'transient upload error',
        botDirectReply: { messageId: 'm-9', label: 'Chief' },
      })

      // Not persisted yet before debounce settles
      expect(await readClientCache('composer-draft', key, { schemaVersion: 1 })).toBeNull()

      await vi.advanceTimersByTimeAsync(260)

      const stored = await readClientCache<Record<string, unknown>>('composer-draft', key, { schemaVersion: 1 })
      expect(stored?.environmentId).toBe('env-1')
      expect(stored?.payload).toEqual({
        input: 'draft text',
        quotes: ['quoted snippet'],
        botDirectReply: { messageId: 'm-9', label: 'Chief' },
      })
      expect(stored?.payload).not.toHaveProperty('attachments')
      expect(stored?.payload).not.toHaveProperty('attachmentError')

      // Simulate restart: hydrates pure text + quotes + botDirectReply with empty attachments
      resetComposerDraftsForTests({ keepStorage: true })
      const listener = vi.fn()
      const unsub = subscribeComposerDraft(listener)
      try {
        await hydrateComposerDrafts()
        expect(getComposerDraft(key)).toEqual({
          input: 'draft text',
          quotes: ['quoted snippet'],
          attachments: [],
          botDirectReply: { messageId: 'm-9', label: 'Chief' },
        })
        expect(listener).toHaveBeenCalledWith(
          key,
          expect.objectContaining({ input: 'draft text', quotes: ['quoted snippet'], attachments: [] }),
        )
      } finally {
        unsub()
      }
    })

    it('clears persisted draft immediately on empty/send and cancels pending debounced writes', async () => {
      vi.useFakeTimers()
      const key = draftKey('conv-clear')
      setComposerDraft(key, { input: 'about to send', quotes: [], attachments: [] })
      await vi.advanceTimersByTimeAsync(260)
      expect(await readClientCache('composer-draft', key, { schemaVersion: 1 })).not.toBeNull()

      // Clear draft (as on send)
      setComposerDraft(key, { input: '', quotes: [], attachments: [] })
      expect(await readClientCache('composer-draft', key, { schemaVersion: 1 })).toBeNull()

      // Rapid edit followed by clear before debounce elapses never writes stale text
      setComposerDraft(key, { input: 'ephemeral', quotes: [], attachments: [] })
      setComposerDraft(key, { input: '', quotes: [], attachments: [] })
      await vi.advanceTimersByTimeAsync(500)
      expect(await readClientCache('composer-draft', key, { schemaVersion: 1 })).toBeNull()
    })

    it('does not wipe an unhydrated persisted draft on an empty-to-empty initial mount write', async () => {
      const key = draftKey('conv-mount-safe')
      setComposerDraft(key, { input: 'saved before restart', quotes: ['q1'], attachments: [] })
      await flushComposerDraftPersistence()

      resetComposerDraftsForTests({ keepStorage: true })
      // Simulate InputBar initial effect emitting empty state before hydration runs
      setComposerDraft(key, { input: '', quotes: [], attachments: [] })

      await hydrateComposerDrafts()
      expect(getComposerDraft(key)).toEqual({
        input: 'saved before restart',
        quotes: ['q1'],
        attachments: [],
      })
    })

    it('moves persisted draft from old key to new key on migration', async () => {
      const fromKey = draftKey(null)
      const toKey = draftKey('conv-migrated')
      setComposerDraft(fromKey, { input: 'migrating text', quotes: ['q'], attachments: [] })
      await flushComposerDraftPersistence()
      expect(await readClientCache('composer-draft', fromKey, { schemaVersion: 1 })).not.toBeNull()

      expect(migrateNewChatDraft(fromKey, toKey)).toBe(true)
      await flushComposerDraftPersistence()

      expect(await readClientCache('composer-draft', fromKey, { schemaVersion: 1 })).toBeNull()
      expect((await readClientCache<{ input: string }>('composer-draft', toKey, { schemaVersion: 1 }))?.payload.input).toBe(
        'migrating text',
      )
    })

    it('persists and hydrates structured quotes with comments and source locations while rejecting malformed quote payloads', async () => {
      const key = draftKey('conv-structured-quote')
      const structuredQuote = {
        text: '原文片段内容',
        comment: '帮我改得更简练',
        source: {
          messageId: 'msg-42',
          scope: 'segment:seg-1',
          start: 10,
          length: 6,
          prefix: '原文片段内容',
          suffix: '',
        },
      }
      setComposerDraft(key, {
        input: '请参考引用',
        quotes: ['legacy plain quote', structuredQuote],
        attachments: [],
      })
      await flushComposerDraftPersistence()

      // Mutating caller object after write must not corrupt stored draft.
      structuredQuote.source.messageId = 'mutated'
      resetComposerDraftsForTests({ keepStorage: true })
      await hydrateComposerDrafts()
      expect(getComposerDraft(key)).toEqual({
        input: '请参考引用',
        quotes: [
          'legacy plain quote',
          {
            text: '原文片段内容',
            comment: '帮我改得更简练',
            source: {
              messageId: 'msg-42',
              scope: 'segment:seg-1',
              start: 10,
              length: 6,
              prefix: '原文片段内容',
              suffix: '',
            },
          },
        ],
        attachments: [],
      })

      // Malformed quote source (length <= 0) must be discarded on hydration.
      const badKey = draftKey('conv-bad-quote')
      await writeClientCache(
        'composer-draft',
        badKey,
        {
          input: 'bad',
          quotes: [{ text: 'x', source: { messageId: 'm1', scope: '', start: 0, length: 0, prefix: 'x', suffix: '' } }],
        },
        { schemaVersion: 1 },
      )
      resetComposerDraftsForTests({ keepStorage: true })
      await hydrateComposerDrafts()
      expect(getComposerDraft(badKey)).toBeUndefined()
    })
  })
})

it('moves a reading quote and pending attachment scope to the real conversation', () => {
  const pending = beginComposerDraftOperation('reading-paper')
  setComposerDraft('reading-paper', { input: 'Explain this', quotes: ['[第 2 页](#reading-page-2) evidence'], attachments: [] })
  expect(migrateComposerDraft('reading-paper', 'real-reading-chat')).toBe(true)
  expect(pending.key).toBe('real-reading-chat')
  expect(getComposerDraft('reading-paper')).toBeUndefined()
  expect(getComposerDraft('real-reading-chat')?.quotes).toEqual(['[第 2 页](#reading-page-2) evidence'])
  pending.release()
})
