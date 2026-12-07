import { describe, expect, it } from 'vitest'
import { formatToolResultPreview } from './toolResultPreview'

describe('formatToolResultPreview', () => {
  it('returns empty string for blank input', () => {
    expect(formatToolResultPreview('')).toBe('')
    expect(formatToolResultPreview('   ')).toBe('')
  })

  it('keeps line breaks in plain text previews', () => {
    expect(formatToolResultPreview('  hello\n   world  ')).toBe('hello\n   world')
  })

  it('clamps very long output without collapsing its lines', () => {
    const raw = Array.from({ length: 400 }, (_, i) => `line ${i} ${'x'.repeat(40)}`).join('\n')
    const preview = formatToolResultPreview(raw)
    expect(preview.endsWith('…')).toBe(true)
    expect(preview).toContain('\nline 1 ')
    expect(preview.length).toBeLessThan(raw.length)
  })

  it('extracts Tavily answer from JSON stdout', () => {
    const raw = JSON.stringify({ answer: 'Paris is the capital of France.' })
    expect(formatToolResultPreview(raw)).toContain('Paris is the capital')
  })

  it('summarizes Tavily search results', () => {
    const raw = JSON.stringify({
      query: 'kivio',
      results: [{ title: 'Kivio Docs', content: 'Screen-level AI assistant', url: 'https://example.com' }],
    })
    const preview = formatToolResultPreview(raw)
    expect(preview).toContain('1')
    expect(preview).toContain('Kivio Docs')
  })

  it('handles stdout: prefixed JSON bodies', () => {
    const raw = `stdout: ${JSON.stringify({ answer: 'done' })}`
    expect(formatToolResultPreview(raw)).toContain('done')
  })
})
