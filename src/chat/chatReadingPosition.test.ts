import { environmentReadScope, selectEnvironmentView } from '../api/environmentView'
import { afterEach, expect, it } from 'vitest'
import {
  clearChatReadingPositions, readingWindowAnchor,
  recallChatReadingPosition, rememberChatReadingPosition,
} from './chatReadingPosition'

afterEach(clearChatReadingPositions)

it('keeps only recent conversation reading positions', () => {
  const position = { following: false, rowKey: 'message-1', rowOffset: 24, scrollTop: 400, layoutKey: 'wide' }
  rememberChatReadingPosition('first', position)
  for (let index = 0; index < 24; index += 1) {
    rememberChatReadingPosition(String(index), { ...position, rowKey: String(index) })
  }
  expect(recallChatReadingPosition('first')).toBeNull()
  expect(recallChatReadingPosition('23')?.rowKey).toBe('23')
})

it('restores the right host even if the previous list unmounts after the next selection', () => {
  const mac = {}
  const win = {}
  const position = { following: false, rowKey: 'windows-row', rowOffset: 24, scrollTop: 400, layoutKey: 'wide' }
  try {
    selectEnvironmentView('mac', true, mac)
    const previous = environmentReadScope()
    selectEnvironmentView('win', false, win)
    rememberChatReadingPosition('same', position)
    rememberChatReadingPosition('same', { ...position, rowKey: 'mac-row' }, previous)
    expect(readingWindowAnchor('same')).toBe('windows-row')
    selectEnvironmentView('mac', true, mac)
    expect(readingWindowAnchor('same')).toBe('mac-row')
    selectEnvironmentView('win', false, win)
    expect(readingWindowAnchor('same')).toBe('windows-row')
    selectEnvironmentView('win', false, {})
    expect(readingWindowAnchor('same')).toBeUndefined()
  } finally {
    selectEnvironmentView('', true)
  }
})
