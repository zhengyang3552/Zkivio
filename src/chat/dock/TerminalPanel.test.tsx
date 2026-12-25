import { insertTextIntoComposer } from '../composerInsert'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { selectEnvironmentView } from '../../api/environmentView'
import { i18n } from '../../components/i18n'
import { TerminalPanel } from './TerminalPanel'

const stubs = vi.hoisted(() => ({
  close: vi.fn(async () => {}),
  open: vi.fn(async () => ({ sessionId: 'term-1', sessions: [{ sessionId: 'term-1', name: null as string | null }] })),
  read: vi.fn(() => new Promise(() => {})),
  write: vi.fn(),
}))
vi.mock('../composerInsert', () => ({insertTextIntoComposer: vi.fn()}))
vi.mock('../utils', () => ({ isTauriRuntime: () => true }))
vi.mock('./useDockCapabilities', () => ({ useDockCapabilities: () => ({ terminal: true, loading: false }) }))
vi.mock('./terminalApi', () => ({
  terminalApi: () => ({open: stubs.open, close: stubs.close, read: stubs.read, resize: async () => {}}),
}))
vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    options = {}
    buffer = { active: { length: 2, getLine: (i: number) => ({translateToString: () => i === 0 ? '1 failed' : ''}) } }
    loadAddon() {}
    open() {}
    write = stubs.write
    writeln = stubs.write
    onData() { return { dispose() {} } }
    dispose() {}
  },
}))
vi.mock('@xterm/addon-fit', () => ({ FitAddon: class { proposeDimensions() { return undefined } } }))
vi.mock('@xterm/addon-webgl', () => ({ WebglAddon: class { onContextLoss() {} } }))

afterEach(() => {
  cleanup()
  selectEnvironmentView('', true)
  vi.clearAllMocks()
})

describe('TerminalPanel', () => {
  it('detaches on navigation and terminates only when explicitly closed', async () => {
    const panel = <TerminalPanel workdir="/repo" conversationId="first" active lang="en" />
    const { unmount } = render(panel)
    await waitFor(() => expect(stubs.open).toHaveBeenCalledTimes(1))
    unmount()
    expect(stubs.close).not.toHaveBeenCalled()
    render(panel)
    await waitFor(() => expect(stubs.open).toHaveBeenCalledTimes(2))
    fireEvent.click(screen.getByRole('button', {name: i18n.en.dockTerminalKill}))
    await waitFor(() => expect(stubs.close).toHaveBeenCalledTimes(1))
  })

  it('quotes finished project action output only on request', async () => {
    stubs.open.mockResolvedValueOnce({sessionId: 'run', sessions: [{sessionId: 'run', name: 'Test'}]})
    stubs.read.mockResolvedValueOnce({data: '', cursor: 0, code: 1, truncated: false})
    render(<TerminalPanel workdir="/repo" conversationId="first" active lang="en" />)
    const quote = await screen.findByRole('button', {name: 'Quote result'})
    expect(insertTextIntoComposer).not.toHaveBeenCalled()
    fireEvent.click(quote)
    expect(insertTextIntoComposer).toHaveBeenCalledWith('/repo\nTest · exit 1\n1 failed')
  })

  it('ignores late output and stops reading the old session after a device change', async () => {
    let release!: (value: unknown) => void
    stubs.read.mockImplementationOnce(() => new Promise(resolve => { release = resolve }))
    selectEnvironmentView('A', true)
    render(<TerminalPanel workdir="/repo" conversationId="same" active lang="en" />)
    await waitFor(() => expect(stubs.read).toHaveBeenCalledTimes(1))
    act(() => selectEnvironmentView('B'))
    await waitFor(() => expect(stubs.read).toHaveBeenCalledTimes(2))
    await act(async () => release({data: btoa('A only'), cursor: 6, truncated: false, code: null}))
    expect(stubs.write).not.toHaveBeenCalled()
    expect(stubs.read).toHaveBeenCalledTimes(2)
    expect(stubs.close).not.toHaveBeenCalled()
  })
})
