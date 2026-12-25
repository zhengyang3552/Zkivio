import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { environmentView, selectEnvironmentView } from '../../api/environmentView'
import { i18n } from '../../components/i18n'
import { clearFileViewerDraftsForTest, FileViewer } from './FileViewer'

const files = vi.hoisted(() => ({ fsRead: vi.fn(), fsWrite: vi.fn() }))
vi.mock('./api', () => ({ dockApi: files }))
vi.mock('./useDockCapabilities', () => ({
  useDockCapabilities: () => ({ fileWrite: true }), isEmbeddedDock: () => false,
}))
vi.mock('../ChatMarkdown', () => ({ highlightCode: (line: string) => line }))

const props = { workdir: '/same', path: 'notes.txt', lang: 'en' as const, onClose: vi.fn() }
const t = i18n.en
afterEach(() => {
  cleanup()
  clearFileViewerDraftsForTest()
  selectEnvironmentView('', true)
  vi.resetAllMocks()
})
async function edit(text: string) {
  fireEvent.click(await screen.findByRole('button', { name: t.dockViewerEdit }))
  fireEvent.change(screen.getByRole('textbox'), { target: { value: text } })
}

describe('FileViewer', () => {
  it('restores unsaved edits only on the same host, root and file', async () => {
    files.fsRead.mockImplementation(async () => ({ content: environmentView().environmentId }))
    selectEnvironmentView('A', true)
    const view = render(<FileViewer {...props} />)
    await edit('unfinished A')
    act(() => selectEnvironmentView('B'))
    await screen.findByText('B')
    expect(screen.queryByRole('textbox')).toBeNull()
    act(() => selectEnvironmentView('A', true))
    expect(await screen.findByRole('textbox')).toHaveValue('unfinished A')
    view.rerender(<FileViewer {...props} workdir="/other" />)
    await screen.findByText('A')
    expect(screen.queryByRole('textbox')).toBeNull()
    view.rerender(<FileViewer {...props} />)
    expect(await screen.findByRole('textbox')).toHaveValue('unfinished A')
    fireEvent.click(screen.getByRole('button', { name: t.dockViewerCancel }))
    expect(files.fsWrite).not.toHaveBeenCalled()
  })

  it('does not replace a second file with the result of a late save', async () => {
    let finish!: () => void
    files.fsWrite.mockImplementationOnce(() => new Promise<void>(resolve => { finish = resolve }))
    files.fsRead.mockImplementation(async (_wd, path) => ({ content: 'from ' + path }))
    const view = render(<FileViewer {...props} />)
    await edit('pending save')
    fireEvent.click(screen.getByRole('button', { name: t.dockViewerSave }))
    await waitFor(() => expect(files.fsWrite).toHaveBeenCalledTimes(1))
    view.rerender(<FileViewer {...props} path="second.txt" />)
    await screen.findByText('from second.txt')
    await act(async () => finish())
    expect(screen.getByText('from second.txt')).toBeInTheDocument()
    expect(files.fsWrite.mock.calls).toEqual([['/same', 'notes.txt', 'pending save']])
  })

  it('keeps a draft recoverable without overwriting a newer disk version', async () => {
    files.fsRead.mockResolvedValueOnce({ content: 'old text' }).mockResolvedValue({ content: 'incoming text' })
    const view = render(<FileViewer {...props} />)
    await edit('draft')
    view.unmount()
    render(<FileViewer {...props} />)
    expect(await screen.findByRole('textbox')).toHaveValue('draft')
    expect(screen.getByRole('button', { name: t.dockViewerSave })).toBeDisabled()
    fireEvent.click(screen.getByRole('button', { name: t.dockViewerCancel }))
    expect(await screen.findByText('incoming text')).toBeInTheDocument()
    expect(files.fsWrite).not.toHaveBeenCalled()
  })

  it('caps in-memory drafts with an LRU limit of 32 entries', async () => {
    files.fsRead.mockImplementation(async (_wd, path) => ({ content: `orig:${path}` }))
    const view = render(<FileViewer {...props} path="file-0.txt" />)
    for (let i = 0; i < 34; i++) {
      view.rerender(<FileViewer {...props} path={`file-${i}.txt`} />)
      await edit(`draft-${i}`)
    }
    // Oldest untouched draft (file-0.txt) was evicted
    view.rerender(<FileViewer {...props} path="file-0.txt" />)
    expect(await screen.findByText('orig:file-0.txt')).toBeInTheDocument()
    expect(screen.queryByRole('textbox')).toBeNull()

    // Recent draft (file-33.txt) is still retained
    view.rerender(<FileViewer {...props} path="file-33.txt" />)
    expect(await screen.findByRole('textbox')).toHaveValue('draft-33')
  })
})
