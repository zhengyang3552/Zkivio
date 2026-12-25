// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import { environmentView, selectEnvironmentView } from '../api/environmentView'
import { draftKey } from './composerDraft'
import { forgetPendingSend, hasTrackedSend, pendingSend, trackSend, verifySend } from './pendingSends'
import type { Conversation } from './types'

const messageId = 'msg_00000000-0000-4000-a000-000000000001'
const viewForA = () => {
  selectEnvironmentView('A')
  return environmentView()
}
afterEach(() => {
  vi.restoreAllMocks()
  localStorage.clear()
  selectEnvironmentView('', true)
})

describe('pending message confirmations', () => {
  it('persists only an identity and resolves the matching operation independently', () => {
    const a = viewForA()
    const end = trackSend(a, 'same', messageId)
    expect(hasTrackedSend(draftKey('same', a))).toBe(true)
    expect(pendingSend(a, 'same')).toBeNull()
    expect(localStorage.length).toBe(1)
    expect(localStorage.getItem(localStorage.key(0)!)).toBe('1')
    end(true)
    expect(hasTrackedSend(draftKey('same', a))).toBe(false)
    selectEnvironmentView('B')
    expect(pendingSend(environmentView(), 'same')).toBeNull()
    expect(pendingSend(a, 'other')).toBeNull()
    const next = messageId.slice(0, -1) + '2'
    trackSend(a, 'same', next)(true)
    expect(pendingSend(a, 'same')).toBe(messageId)
    forgetPendingSend(a, 'same', messageId)
    expect(pendingSend(a, 'same')).toBe(next)
    forgetPendingSend(a, 'same', next)
    expect(localStorage.length).toBe(0)
  })

  it('does not accept a text match, a local echo, a different owner or a late reply', async () => {
    const a = viewForA()
    const message = { id: messageId, role: 'user', content: 'same text' }
    const saved = { id: 'same', environmentId: 'A', messages: [message] } as Conversation
    const read = vi.fn().mockResolvedValue(saved)
    const lookup = () => verifySend(a, 'same', messageId, read)
    for (const patch of [{ id: 'other' }, { environmentId: 'B' }, { messages: [{ ...message, id: 'other' }] },
      { messages: [{ ...message, role: 'assistant' }] }, { messages: [{ ...message, optimistic: true }] }]) {
      read.mockResolvedValueOnce({ ...saved, ...patch })
      expect(await lookup()).toBeNull()
    }
    expect(await lookup()).toBe(saved)
    expect(read).toHaveBeenCalledWith('same', messageId)
    const late = lookup()
    selectEnvironmentView('B')
    selectEnvironmentView('A')
    expect(await late).toBeNull()
  })

  it('keeps checking in memory when durable storage is unavailable', () => {
    const view = viewForA()
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new Error('quota') })
    trackSend(view, 'same', messageId)(true)
    expect(pendingSend(view, 'same')).toBe(messageId)
    forgetPendingSend(view, 'same', messageId)
    expect(pendingSend(view, 'same')).toBeNull()
  })
})
