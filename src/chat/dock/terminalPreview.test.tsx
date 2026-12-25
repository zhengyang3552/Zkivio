import { act, cleanup, renderHook } from '@testing-library/react'
import { afterEach, expect, it } from 'vitest'
import { environmentView, selectEnvironmentView } from '../../api/environmentView'
import { forgetTerminalPreview, terminalPreviewReader, useTerminalPreviewUrl } from './terminalPreview'

afterEach(() => {
  cleanup()
  for (const thread of ['thread', 'same']) forgetTerminalPreview(environmentView(), '/repo', thread, 'session')
  selectEnvironmentView('', true)
})

it('parses complete terminal origins without leaking paths, secrets or split ports', () => {
  const { result } = renderHook(() => useTerminalPreviewUrl('/repo', 'thread'))
  const read = terminalPreviewReader(environmentView(), '/repo', 'thread', 'session')
  const append = (text: string, truncated = false) => act(() => read(new TextEncoder().encode(text), truncated))
  append('Local: \x1b[36mhttp://localhost:\x1b[1m51')
  expect(result.current).toBeUndefined()
  append('73\x1b[22m/path?token=foo#secret\x1b[0m\r\n')
  expect(result.current).toBe('http://localhost:5173')
  append('https://user:pw@localhost:443/ http://127.0.0.1:80@evil.com/ http://example.com:8080/\n')
  append('http://localhost:65536/ http://127.0.0.1:0/ http://localhost:8080.bad/\n')
  append('\x1b]8;;http://localhost:3333/\x07link\x1b]8;;\x07\n')
  expect(result.current).toBe('http://localhost:5173')
  append('http://localhost:45')
  append('99/', true)
  expect(result.current).toBe('http://localhost:5173')
  append('\nhttp://127.0.0.1:3000/ https://[::1]:4343?token=secret\r\n')
  expect(result.current).toBe('https://[::1]:4343')
  act(() => forgetTerminalPreview(environmentView(), '/repo', 'thread', 'session'))
  expect(result.current).toBeUndefined()
})

it('isolates device, repository and thread, ignoring output from a retired view', () => {
  selectEnvironmentView('A', true)
  const { result, rerender } = renderHook(({dir, thread}) => useTerminalPreviewUrl(dir, thread), {
    initialProps: {dir: '/repo', thread: 'same'},
  })
  const read = terminalPreviewReader(environmentView(), '/repo', 'same', 'session')
  act(() => read(new TextEncoder().encode('http://localhost:4321/\n'), false))
  expect(result.current).toBe('http://localhost:4321')
  rerender({ dir: '/repo', thread: 'other' })
  expect(result.current).toBeUndefined()
  rerender({ dir: '/another', thread: 'same' })
  expect(result.current).toBeUndefined()
  act(() => selectEnvironmentView('B'))
  rerender({ dir: '/repo', thread: 'same' })
  expect(result.current).toBeUndefined()
  act(() => forgetTerminalPreview(environmentView(), '/repo', 'same', 'session'))
  act(() => selectEnvironmentView('A', true))
  act(() => read(new TextEncoder().encode('http://localhost:9999/\n'), false))
  expect(result.current).toBe('http://localhost:4321')
})
