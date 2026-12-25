// @vitest-environment jsdom
import { act, cleanup, renderHook } from '@testing-library/react'
import { afterEach, expect, it } from 'vitest'
import { selectEnvironmentView } from '../../api/environmentView'
import { useConversationRunMarks } from './useConversationRunMarks'

afterEach(() => {
  cleanup()
  selectEnvironmentView('', true)
  localStorage.clear()
})

it('keeps unread and failed marks independent when two devices use the same conversation id', () => {
  function visit(id: string) {
    selectEnvironmentView(id, id === 'desktop')
    return renderHook(() => useConversationRunMarks(undefined))
  }
  const desktop = visit('desktop')
  act(() => desktop.result.current.recordOutcome('shared', 'done'))
  desktop.unmount()
  const remote = visit('remote')
  expect(remote.result.current.marks.has('shared')).toBe(false)
  act(() => remote.result.current.recordOutcome('shared', 'error'))
  remote.unmount()
  expect(visit('desktop').result.current.marks.get('shared')).toBe('unread')
  expect(visit('remote').result.current.marks.get('shared')).toBe('failed')
})
