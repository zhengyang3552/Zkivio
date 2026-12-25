import katex from 'katex'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { clearMathTypesetCache, typesetMath } from './mathTypeset'

describe('typesetMath', () => {
  beforeEach(() => {
    clearMathTypesetCache()
  })

  afterEach(() => {
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
    clearMathTypesetCache()
  })

  it('caches repeated calls for the same formula and separates inline vs display keys', () => {
    const spy = vi.spyOn(katex, 'renderToString')

    const inlineFirst = typesetMath('x^2 + y^2', false)
    const inlineSecond = typesetMath('x^2 + y^2', false)
    expect(inlineFirst).not.toBeNull()
    expect(inlineSecond).toBe(inlineFirst)
    expect(spy).toHaveBeenCalledTimes(1)

    const displayFirst = typesetMath('x^2 + y^2', true)
    const displaySecond = typesetMath('x^2 + y^2', true)
    expect(displayFirst).not.toBeNull()
    expect(displayFirst).not.toBe(inlineFirst)
    expect(displaySecond).toBe(displayFirst)
    expect(spy).toHaveBeenCalledTimes(2)

    clearMathTypesetCache()
    const inlineAfterClear = typesetMath('x^2 + y^2', false)
    expect(inlineAfterClear).toBe(inlineFirst)
    expect(spy).toHaveBeenCalledTimes(3)
  })

  it('preserves strict-then-lenient fallback for malformed TeX and caches non-null fallback output', () => {
    const spy = vi.spyOn(katex, 'renderToString')

    const first = typesetMath('\\frac{a', false)
    expect(first).toContain('katex-error')
    expect(first).toContain('var(--color-muted-foreground)')
    // First call tries strict (throws) then lenient fallback (succeeds).
    expect(spy).toHaveBeenCalledTimes(2)
    expect(spy.mock.calls[0]?.[1]).toMatchObject({ displayMode: false, throwOnError: true })
    expect(spy.mock.calls[1]?.[1]).toMatchObject({
      displayMode: false,
      throwOnError: false,
      strict: 'ignore',
      errorColor: 'var(--color-muted-foreground)',
    })

    const second = typesetMath('\\frac{a', false)
    expect(second).toBe(first)
    expect(spy).toHaveBeenCalledTimes(2)
  })

  it('does not cache hard failure nulls when both strict and lenient rendering throw', () => {
    let fail = true
    const spy = vi.spyOn(katex, 'renderToString').mockImplementation((tex, options) => {
      if (fail) throw new Error('hard failure')
      return `<rendered display="${String(options?.displayMode)}">${tex}</rendered>`
    })

    expect(typesetMath('a + b', false)).toBeNull()
    expect(spy).toHaveBeenCalledTimes(2)

    // Retry must not return a cached null once KaTeX recovers.
    fail = false
    const recovered = typesetMath('a + b', false)
    expect(recovered).toBe('<rendered display="false">a + b</rendered>')
    expect(spy).toHaveBeenCalledTimes(3)

    // Now the successful result is cached.
    expect(typesetMath('a + b', false)).toBe(recovered)
    expect(spy).toHaveBeenCalledTimes(3)
  })

  it('uses native MathML fast path for simple inline algebra and htmlAndMathml for display or rich TeX', async () => {
    vi.resetModules()
    vi.stubGlobal('MathMLElement', class MockMathMLElement {})
    vi.stubGlobal('CSS', { supports: (prop: string, value: string) => prop === 'math-style' && value === 'normal' })

    const freshKatex = (await import('katex')).default
    const freshModule = await import('./mathTypeset')
    freshModule.clearMathTypesetCache()
    const spy = vi.spyOn(freshKatex, 'renderToString')

    const simpleInline = freshModule.typesetMath('\\frac{a}{b} + 1', false)
    expect(simpleInline).not.toBeNull()
    expect(spy).toHaveBeenLastCalledWith('\\frac{a}{b} + 1', {
      displayMode: false,
      output: 'mathml',
      throwOnError: true,
    })

    // Repeated call hits cache without invoking KaTeX again.
    expect(freshModule.typesetMath('\\frac{a}{b} + 1', false)).toBe(simpleInline)
    expect(spy).toHaveBeenCalledTimes(1)

    // Display mode keeps htmlAndMathml even for simple algebra.
    freshModule.typesetMath('\\frac{a}{b} + 1', true)
    expect(spy).toHaveBeenLastCalledWith('\\frac{a}{b} + 1', {
      displayMode: true,
      output: 'htmlAndMathml',
      throwOnError: true,
    })

    // Richer TeX commands inline also stay on htmlAndMathml.
    freshModule.typesetMath('\\sum_{i=1}^n x_i', false)
    expect(spy).toHaveBeenLastCalledWith('\\sum_{i=1}^n x_i', {
      displayMode: false,
      output: 'htmlAndMathml',
      throwOnError: true,
    })

    freshModule.clearMathTypesetCache()
    vi.resetModules()
  })
})
