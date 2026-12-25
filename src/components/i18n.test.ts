// @vitest-environment jsdom
import { createElement } from 'react'
import { act, render, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'
import {
  __resetLazyLocalesForTest,
  ensureLocale,
  i18n,
  isLocaleLoaded,
  LangContext,
  useLocale,
  useT,
} from './i18n'

function placeholders(text: string): string[] {
  return Array.from(new Set(text.match(/\{[a-zA-Z0-9_]+\}/g) ?? [])).sort()
}

describe('i18n integrity & lazy locale loading', () => {
  afterEach(async () => {
    await ensureLocale('en')
  })

  it('keeps zh and en keys symmetric with matching placeholders and no broken trailing escapes', async () => {
    const zh = await ensureLocale('zh')
    const en = await ensureLocale('en')
    const zhKeys = Object.keys(zh).sort()
    const enKeys = Object.keys(en).sort()
    expect(enKeys).toEqual(zhKeys)
    expect(Object.keys(i18n.en).sort()).toEqual(zhKeys)

    const broken: string[] = []
    for (const key of zhKeys as Array<keyof typeof zh>) {
      const zhVal = zh[key]
      const enVal = en[key]
      if (typeof zhVal !== 'string' || typeof enVal !== 'string') continue
      if (zhVal.endsWith('\\') || enVal.endsWith('\\')) broken.push(`${key}: trailing backslash`)
      const zhVars = placeholders(zhVal)
      const enVars = placeholders(enVal)
      if (zhVars.join(',') !== enVars.join(',')) {
        broken.push(`${key}: zh=[${zhVars.join(',')}] vs en=[${enVars.join(',')}]`)
      }
    }
    expect(broken).toEqual([])
  })

  it('lazily loads en on demand, deduplicates concurrent loads, and falls back to zh until ready', async () => {
    __resetLazyLocalesForTest()
    expect(isLocaleLoaded('zh')).toBe(true)
    expect(isLocaleLoaded('en')).toBe(false)

    // Synchronous read before en is loaded returns zh safely and kicks off lazy loading
    const initialFallback = i18n.en
    expect(initialFallback.settings).toBe(i18n.zh.settings)

    const [first, second] = await Promise.all([ensureLocale('en'), ensureLocale('en')])
    expect(first).toBe(second)
    expect(isLocaleLoaded('en')).toBe(true)
    expect(i18n.en.settings).toBe('Settings')
  })

  it('reactively re-renders useT() and useLocale() consumers once the lazy en chunk resolves', async () => {
    __resetLazyLocalesForTest()
    expect(isLocaleLoaded('en')).toBe(false)

    function Consumer() {
      const tFromCtx = useT()
      const tDirect = useLocale('en')
      return createElement('div', null, [
        createElement('span', { key: 'ctx', 'data-testid': 'ctx' }, tFromCtx.settings),
        createElement('span', { key: 'direct', 'data-testid': 'direct' }, tDirect.tabGeneral),
      ])
    }

    render(
      createElement(
        LangContext.Provider,
        { value: 'en' },
        createElement(Consumer),
      ),
    )

    await waitFor(() => {
      expect(screen.getByTestId('ctx').textContent).toBe('Settings')
      expect(screen.getByTestId('direct').textContent).toBe('General')
    })

    // Switching back to zh stays synchronous even if en is reset again
    act(() => {
      __resetLazyLocalesForTest()
    })
    expect(i18n.zh.settings).toBe('设置')
  })
})
