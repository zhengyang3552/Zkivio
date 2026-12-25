import { render } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ChatMarkdown, clearHighlightCache, getHighlightCacheStats, highlightCode } from './ChatMarkdown'

describe('highlightCode cache bounds', () => {
  beforeEach(() => {
    clearHighlightCache()
  })

  afterEach(() => {
    vi.unstubAllGlobals()
    clearHighlightCache()
  })

  it('reuses cached ReactNode arrays by language and source, and resets on clearHighlightCache', () => {
    const first = highlightCode('const answer = 42', 'ts')
    const second = highlightCode('const answer = 42', 'ts')
    const differentLang = highlightCode('const answer = 42', 'python')

    expect(second).toBe(first)
    expect(differentLang).not.toBe(first)
    expect(getHighlightCacheStats().size).toBe(2)
    expect(getHighlightCacheStats().totalBytes).toBeGreaterThan(0)

    clearHighlightCache()
    expect(getHighlightCacheStats().size).toBe(0)
    expect(getHighlightCacheStats().totalBytes).toBe(0)
    expect(highlightCode('const answer = 42', 'ts')).not.toBe(first)
  })

  it('enforces maxEntries with LRU promotion on cache hits', () => {
    const { maxEntries } = getHighlightCacheStats()
    const firstKey = 'const v0 = 0'
    const secondKey = 'const v1 = 1'

    const firstNodes = highlightCode(firstKey, 'ts')
    const secondNodes = highlightCode(secondKey, 'ts')

    for (let i = 2; i < maxEntries; i++) {
      highlightCode(`const v${i} = ${i}`, 'ts')
    }
    expect(getHighlightCacheStats().size).toBe(maxEntries)

    // Promote firstKey so secondKey becomes the least-recently-used entry.
    expect(highlightCode(firstKey, 'ts')).toBe(firstNodes)

    // Inserting one more entry must evict secondKey, not firstKey.
    highlightCode(`const v${maxEntries} = ${maxEntries}`, 'ts')
    expect(getHighlightCacheStats().size).toBe(maxEntries)
    expect(highlightCode(firstKey, 'ts')).toBe(firstNodes)
    expect(highlightCode(secondKey, 'ts')).not.toBe(secondNodes)
  })

  it('evicts older entries when total approximate bytes exceed the memory budget before hitting maxEntries', () => {
    const { maxEntries, maxBytes, maxEntryBytes } = getHighlightCacheStats()
    // Plain-text blocks with ~240k chars each: ~960 KiB estimated bytes (< 1.5 MiB maxEntryBytes).
    const payload = 'a'.repeat(240_000)
    const blocks: Array<{ code: string; nodes: ReturnType<typeof highlightCode> }> = []

    for (let i = 0; i < 8; i++) {
      const code = `${i}:${payload}`
      const nodes = highlightCode(code, 'text')
      blocks.push({ code, nodes })
      const stats = getHighlightCacheStats()
      expect(stats.totalBytes).toBeLessThanOrEqual(maxBytes)
      expect(stats.size).toBeLessThan(maxEntries)
    }

    const stats = getHighlightCacheStats()
    expect(stats.size).toBeGreaterThan(0)
    expect(stats.size).toBeLessThan(8)
    expect(stats.totalBytes).toBeGreaterThan(0)
    expect(stats.totalBytes).toBeLessThanOrEqual(maxBytes)
    expect(maxEntryBytes).toBeLessThanOrEqual(maxBytes)

    // Oldest block was evicted by byte budget, while the most recent block remains cached.
    expect(highlightCode(blocks[7].code, 'text')).toBe(blocks[7].nodes)
    expect(highlightCode(blocks[0].code, 'text')).not.toBe(blocks[0].nodes)
  })

  it('skips caching oversized code blocks without evicting existing cached entries', () => {
    const warmCode = 'const keepMe = true'
    const warmNodes = highlightCode(warmCode, 'ts')
    const before = getHighlightCacheStats()
    expect(before.size).toBe(1)

    // ~500k chars -> > 2 MiB estimated bytes, exceeding maxEntryBytes (1.5 MiB).
    const giantCode = 'x'.repeat(500_000)
    const giantFirst = highlightCode(giantCode, 'text')
    const afterGiant = getHighlightCacheStats()

    // Giant block still highlights accurately, is not cached, and leaves warm entry intact.
    expect(giantFirst).toEqual([giantCode])
    expect(afterGiant.size).toBe(before.size)
    expect(afterGiant.totalBytes).toBe(before.totalBytes)
    expect(highlightCode(warmCode, 'ts')).toBe(warmNodes)
    expect(highlightCode(giantCode, 'text')).not.toBe(giantFirst)
  })

  it('accounts for token span overhead in approximate byte accounting', () => {
    const denseTs = 'const a = 1 + 2;\n'.repeat(200)
    const sameLengthPlain = 'a'.repeat(denseTs.length)

    highlightCode(sameLengthPlain, 'text')
    const plainBytes = getHighlightCacheStats().totalBytes

    clearHighlightCache()
    highlightCode(denseTs, 'ts')
    const denseBytes = getHighlightCacheStats().totalBytes

    expect(denseBytes).toBeGreaterThan(plainBytes * 2)
  })

  it('preserves highlightCache.has semantics for viewport-deferred code blocks', () => {
    class NeverIntersectingObserver {
      observe() {}
      unobserve() {}
      disconnect() {}
    }
    vi.stubGlobal('IntersectionObserver', NeverIntersectingObserver)

    const longCode = Array.from({ length: 60 }, (_, i) => `const line_${i} = ${i}`).join('\n')
    const markdown = `\`\`\`ts\n${longCode}\n\`\`\``

    // Uncached large block inside a scroll viewport defers token spans until approaching viewport.
    const uncached = render(
      <div className="chat-scroll-viewport">
        <ChatMarkdown content={markdown} />
      </div>,
    )
    expect(uncached.container.querySelector('pre code span')).toBeNull()
    uncached.unmount()

    // Once cached, highlightCache.has(...) returns true and spans mount immediately without waiting.
    highlightCode(longCode, 'ts')
    const cached = render(
      <div className="chat-scroll-viewport">
        <ChatMarkdown content={markdown} />
      </div>,
    )
    expect(cached.container.querySelector('pre code span')).not.toBeNull()
    cached.unmount()
  })
})
