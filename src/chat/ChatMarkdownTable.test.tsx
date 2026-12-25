import { describe, expect, it, vi } from 'vitest'
import { render } from '@testing-library/react'
import { readSettledBlock } from './markdown/settledMarkdownBlocks'
import { ChatMarkdown } from './ChatMarkdown'
import { MarkdownStreamingContext } from './markdown/markdownStreaming'

describe('表格', () => {
  it('renders dense tables without retaining oversized cell arrays in the block cache', () => {
    const row = '|' + 'x|'.repeat(100)
    const content = [row, '|' + '---|'.repeat(100), ...Array(100).fill(row)].join('\n')
    const { container } = render(<ChatMarkdown content={content} />)
    expect(container.querySelectorAll('tbody td')).toHaveLength(10000)
    expect(readSettledBlock(content)).toBeUndefined()
  })

  it('renders completed emphasis in a streaming last cell without a trailing pipe', () => {
    const { container } = render(<MarkdownStreamingContext.Provider value>
      <ChatMarkdown content={'| label | value |\n| --- | --- |\n| test | *ready*'} />
    </MarkdownStreamingContext.Provider>)
    expect(container.querySelector('tbody td:last-child')?.textContent).toBe('ready')
  })

  it('keeps streamed rows and the scroll container through a partial line, correction and completion', () => {
    const view = (tail: string, streaming = true, alignment = '---:', first = 'one') => (
      <MarkdownStreamingContext.Provider value={streaming}>
        <ChatMarkdown content={`| name | count |\n| --- | ${alignment} |\n| ${first} | 11 |\n${tail}`} />
      </MarkdownStreamingContext.Provider>
    )
    const { container, rerender } = render(view('| two | 12 |'))
    const row = container.querySelector('tbody tr')!
    const scroll = row.closest('table')!.parentElement!
    scroll.scrollLeft = 70
    rerender(view('| two | 12 |\n| thr'))
    expect(container.querySelector('tbody tr')).toBe(row)
    expect(container.querySelector('tbody tr:last-child')).toHaveTextContent('thr')
    expect(container.querySelectorAll('tbody tr:last-child td')).toHaveLength(2)
    rerender(view('| two | 12 |\n| three | 13 |', true, ':---', 'ONE'))
    expect(row).toHaveTextContent('ONE')
    expect(row.lastElementChild).toHaveStyle({ textAlign: 'left' })
    rerender(view('| two | 12 |\n| three | 13 |', false, ':---', 'ONE'))
    expect(container.querySelector('tbody tr')).toBe(row)
    expect(container.querySelector('table')!.parentElement!.scrollLeft).toBe(70)
    rerender(view('| **two** | 12 |'))
    expect(container.querySelector('td [data-streamdown="strong"]')).toHaveTextContent('two')
  })

  it('reuses streamed formatted rows and falls back for nested and escaped markup', () => {
    const view = (tail: string) => (
      <MarkdownStreamingContext.Provider value>
        <ChatMarkdown content={['| **Worker** | Site | Tag |', '| --- | --- | --- |',
          '| **One** | [Docs](https://example.org/v1) | `run()` |', tail].join('\n')} />
      </MarkdownStreamingContext.Provider>
    )
    const { container, rerender } = render(view('| Two | Test | 2 |'))
    const first = container.querySelector('tbody tr')!
    const link = first.querySelector('a')!
    expect(link).toHaveAttribute('href', 'https://example.org/v1')
    expect(first.querySelector('code')).toHaveTextContent('run()')
    expect(first.querySelector('[data-streamdown="strong"]')).toHaveTextContent('One')
    for (const pending of ['*', '**', '**new*', '`', '[Docs](ht']) {
      rerender(view('| Two | Test | 2 |\n| ' + pending))
      expect(container.querySelector('tbody tr')).toBe(first)
    }
    rerender(view('| Two | Test | 2 |\n| Three | Test | 3 |'))
    expect(container.querySelector('a')).toBe(link)
    expect(container.querySelector('tbody tr')).toBe(first)
    rerender(view('| a\\|b | [**Docs**](https://example.org) | Tag |'))
    expect(container.querySelector('tbody tr:last-child td')).toHaveTextContent('a|b')
    expect(container.querySelector('tbody tr:last-child a [data-streamdown="strong"]')).toHaveTextContent('Docs')
  })

  it('列对齐透传到单元格（remark-gfm 的 text-align 内联样式）', () => {
    const md = ['| 左 | 中 | 右 |', '| :--- | :---: | ---: |', '| a | b | c |'].join('\n')
    const { container } = render(<ChatMarkdown content={md} />)
    const ths = Array.from(container.querySelectorAll('th'))
    expect(ths.map((th) => th.style.textAlign)).toEqual(['left', 'center', 'right'])
    const tds = Array.from(container.querySelectorAll('td'))
    expect(tds.map((td) => td.style.textAlign)).toEqual(['left', 'center', 'right'])
  })

  it('keeps large result tables complete and renders inline Markdown when a cell uses it', () => {
    const lines = ['| 分片 | 延迟 |', '| :--- | ---: |', ...Array.from({ length: 350 },
      (_, i) => `| worker-${i} | ${i} |`)]
    const { container, rerender } = render(<ChatMarkdown content={lines.join('\n')} />)
    expect(container.querySelectorAll('tbody tr')).toHaveLength(350)
    expect(container.querySelector('tbody tr:last-child td:last-child')).toHaveTextContent('349')
    expect(container.querySelector('tbody tr:last-child td:last-child')).toHaveStyle({ textAlign: 'right' })
    rerender(<ChatMarkdown content={[...lines.slice(0, -1), '| final-worker | 901 |'].join('\n')} />)
    expect(container.querySelectorAll('tbody tr')).toHaveLength(350)
    expect(container.querySelector('tbody tr:last-child td:last-child')).toHaveTextContent('901')
    rerender(<ChatMarkdown content={[...lines, '| **重点** | 400 |'].join('\n')} />)
    expect(container.querySelector('tbody tr:last-child td:first-child')).toHaveTextContent('重点')
  })

})

it('mounts every table and code block in a settled answer before scrolling', () => {
  class OffscreenObserver {
    observe() {}
    unobserve() {}
    disconnect() {}
  }
  vi.stubGlobal('IntersectionObserver', OffscreenObserver)
  try {
    const sections = Array.from({ length: 32 }, (_, i) => [
      `## Section ${i}`, '', '| Worker | Cost |', '| --- | ---: |', `| worker-${i} | **${i}** |`,
      '', '```ts', `const worker${i} = ${i}`, '```', '', 'Review the complete measurement for this worker.', '',
    ].join('\n'))
    const { container } = render(<div className="chat-scroll-viewport">
      <ChatMarkdown content={sections.join('\n')} />
    </div>)
    expect(container.querySelectorAll('table')).toHaveLength(sections.length)
    expect(container.querySelectorAll('pre')).toHaveLength(sections.length)
    expect(container.querySelectorAll('table')[31]).toHaveTextContent('worker-31')
    expect(container.querySelectorAll('pre')[31]).toHaveTextContent('const worker31 = 31')
  } finally {
    vi.unstubAllGlobals()
  }
})
