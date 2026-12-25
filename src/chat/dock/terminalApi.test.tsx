import { afterEach, expect, it, vi } from 'vitest'
import { environmentView, selectEnvironmentView } from '../../api/environmentView'
import { bindDesktopIpc, type DesktopIpc } from '../../api/environmentIpc'
import { terminalApi } from './terminalApi'

afterEach(() => selectEnvironmentView('', true))

it('binds terminal operations to the originating view and directory across A → B → A', async () => {
  const invoke = vi.fn(async () => ({}))
  const unbind = bindDesktopIpc({ invoke } as unknown as DesktopIpc)
  try {
    selectEnvironmentView('A', true)
    const owner = environmentView()
    const original = terminalApi(owner, '/repo', 'thread')
    const action = { id: 'run', originRevision: owner.revision, workdir: '/repo', name: 'test', command: 'npm test' }
    await original.write('term-a', 'input')
    expect(invoke).toHaveBeenCalledWith('dock_terminal_write', {
      workdir: '/repo', sessionId: 'term-a', data: 'input',
    }, undefined, owner)
    expect(() => terminalApi(owner, '/another', 'thread').open(action)).toThrow()
    selectEnvironmentView('B')
    await expect(original.close('term-a')).rejects.toMatchObject({ name: 'AbortError' })
    expect(() => terminalApi(environmentView(), '/repo', 'thread').open(action)).toThrow()
    selectEnvironmentView('A', true)
    await expect(original.write('term-a', 'delayed')).rejects.toMatchObject({ name: 'AbortError' })
    expect(() => terminalApi(environmentView(), '/repo', 'thread').open(action)).toThrow()
    expect(invoke).toHaveBeenCalledTimes(1)
  } finally {
    unbind()
  }
})
