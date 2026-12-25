// @vitest-environment jsdom
import { afterEach, describe, expect, it } from 'vitest'
import { htmlThemeCss, sanitizeCssTokenValue } from './htmlPreviewTheme'

describe('htmlPreviewTheme CSS sanitization', () => {
  afterEach(() => {
    document.documentElement.style.removeProperty('--font-sans')
    document.documentElement.style.removeProperty('--accent-soft')
    document.documentElement.style.removeProperty('--text')
  })

  it('strips style breakout tokens, braces, semicolons, newlines, comments, and control chars', () => {
    const evil = 'Inter"; } body { display:none; } </style><script>alert(1)</script>\n/* comment */\u0007'
    const sanitized = sanitizeCssTokenValue(evil)
    expect(sanitized).not.toMatch(/<\/style/i)
    expect(sanitized).not.toMatch(/[{};<>\r\n\\]/)
    expect(sanitized).not.toContain('/*')
    expect(sanitized).not.toContain('*/')
    expect(sanitized).not.toContain('"')
  })

  it('preserves valid font lists and theme colors in htmlThemeCss()', () => {
    document.documentElement.style.setProperty('--font-sans', '"示例字体", sans-serif')
    document.documentElement.style.setProperty('--text', '#123456')
    const css = htmlThemeCss()
    expect(css).toContain('--font-sans:"示例字体", sans-serif;')
    expect(css).toContain('--foreground:#123456;')
  })

  it('prevents malformed theme tokens from escaping :root{} or <style> in htmlThemeCss()', () => {
    document.documentElement.style.setProperty('--font-sans', 'Foo</style><script>alert(1)</script>; } body{background:red')
    document.documentElement.style.setProperty('--accent-soft', '#fff; } body{color:red}')
    const css = htmlThemeCss()
    expect(css).not.toMatch(/<\/style/i)
    expect(css).not.toContain('<script')
    // Only the expected CSS rule blocks exist (:root, html, body, a, ::selection)
    expect(css.match(/\{/g)?.length).toBe(5)
    expect(css.match(/\}/g)?.length).toBe(5)
  })
})
