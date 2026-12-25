import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'
import { PreviewPanel } from './PreviewPanel'
import { previewApi } from './previewApi'
import { insertTextIntoComposer } from '../composerInsert'

vi.mock('../composerInsert', () => ({ insertTextIntoComposer: vi.fn() }))
vi.mock('./useDockCapabilities', () => ({
  isEmbeddedDock: () => false,
  useDockCapabilities: () => ({ terminal: true, loading: false }),
}))

afterEach(() => {
  vi.restoreAllMocks()
  cleanup()
})

it('captures only on request and returns the chosen element to the conversation', async () => {
  const capture = vi.spyOn(previewApi, 'capture').mockResolvedValue({
    src: 'data:image/png;base64,iVBOR', truncated: false, elements: [{ role: 'button', name: 'Run tests' }],
  })
  const liveSessions = vi.spyOn(previewApi, 'list')
  const view = render(<PreviewPanel lang="en" workdir="/repo" conversationId="one" previewUrl="http://localhost:3000/" />)
  expect(capture).not.toHaveBeenCalled()
  expect(liveSessions).not.toHaveBeenCalled()
  fireEvent.click(screen.getByRole('button', { name: 'Capture' }))
  fireEvent.click(await screen.findByRole('button', { name: /Run tests/ }))
  expect(capture).toHaveBeenCalledWith('/repo', 'one', 'http://localhost:3000/')
  expect(insertTextIntoComposer).toHaveBeenCalledWith('http://localhost:3000/ · button · Run tests')
  view.rerender(<PreviewPanel lang="en" workdir="/repo" conversationId="two" />)
  expect(screen.queryByText(/Run tests/)).toBeNull()
  expect(screen.getByRole('textbox')).toHaveValue('')
})
