import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { api, type RequestDebugRecord } from '../api/tauri'
import { RequestDebugPanel } from './RequestDebugPanel'

const sampleRecord: RequestDebugRecord = {
  id: 'rec-1',
  source: 'other',
  operation: 'chat.completions',
  model: 'gpt-4o',
  providerId: 'p1',
  providerName: 'OpenAI',
  apiFormat: 'openai',
  status: 'success',
  durationMs: 120,
  createdAt: 1700000000,
  request: {
    url: 'https://api.openai.com/v1/chat/completions',
    headers: {},
    body: { messages: [] },
    stream: false,
  },
  response: {
    statusCode: 200,
    text: 'ok',
  },
}

describe('RequestDebugPanel', () => {
  beforeEach(() => {
    vi.spyOn(api, 'getRequestDebugRecords').mockResolvedValue([sampleRecord])
    vi.spyOn(api, 'clearRequestDebugRecords').mockResolvedValue(undefined)
  })

  afterEach(() => {
    vi.useRealTimers()
    vi.restoreAllMocks()
  })

  it('uses SearchInput, fixes auto-save wording, and delays URL.revokeObjectURL on JSON export', async () => {
    vi.useFakeTimers()
    const createObjectURL = vi.fn(() => 'blob:debug-json')
    const revokeObjectURL = vi.fn()
    vi.stubGlobal('URL', { ...URL, createObjectURL, revokeObjectURL })
    const anchorClick = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {})

    try {
      render(<RequestDebugPanel lang="en" enabled={false} onToggleEnabled={vi.fn()} />)
      await act(async () => {
        await Promise.resolve()
      })

      expect(screen.getByText(/Changes save automatically\./)).toBeInTheDocument()
      expect(screen.queryByText(/Save settings to apply/)).toBeNull()

      const search = screen.getByRole('textbox', { name: 'Search request records' })
      const searchBox = search.closest('.kv-search') as HTMLElement
      expect(searchBox).not.toBeNull()
      fireEvent.change(search, { target: { value: 'gpt-4o' } })
      expect(within(searchBox).getByRole('button', { name: 'Clear' })).toBeInTheDocument()

      fireEvent.click(screen.getByRole('button', { name: 'Export JSON' }))
      expect(createObjectURL).toHaveBeenCalledOnce()
      expect(anchorClick).toHaveBeenCalledOnce()
      // Must NOT synchronously revoke the blob URL (WKWebView aborts download)
      expect(revokeObjectURL).not.toHaveBeenCalled()

      act(() => {
        vi.advanceTimersByTime(10_000)
      })
      expect(revokeObjectURL).toHaveBeenCalledWith('blob:debug-json')
    } finally {
      vi.unstubAllGlobals()
    }
  })

  it('uses semantic border variable instead of dark:border-l-neutral-700 for unknown sources', async () => {
    const { container } = render(<RequestDebugPanel lang="en" enabled onToggleEnabled={vi.fn()} />)
    await waitFor(() => expect(screen.getAllByText('gpt-4o').length).toBeGreaterThan(0))
    expect(container.innerHTML).not.toContain('dark:border-l-neutral-700')
  })
})
