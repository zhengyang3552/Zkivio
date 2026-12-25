import katex from 'katex'
import 'katex/dist/katex.min.css'
import { LRUCache } from '../../utils/lruCache'

const ERROR_COLOR = 'var(--color-muted-foreground)'
const MATH_TYPESET_CACHE_MAX_ENTRIES = 1000
const MATH_TYPESET_CACHE_MAX_BYTES = 4 * 1024 * 1024
const typesetCache = new LRUCache<string>(
  MATH_TYPESET_CACHE_MAX_ENTRIES,
  MATH_TYPESET_CACHE_MAX_BYTES,
)

// Native MathML avoids a second, much larger HTML tree for basic inline algebra.
// Keep KaTeX's visual layout for display equations and richer TeX constructs.
const nativeMath = typeof MathMLElement !== 'undefined' && typeof CSS !== 'undefined'
  && CSS.supports?.('math-style', 'normal')
const INLINE_ALGEBRA = /^(?:[A-Za-z0-9 .,(){}[\]^_+=*/-]|\\(?:frac|sqrt)(?![A-Za-z]))+$/

/**
 * 把一条 TeX 排成 HTML。与原 rehype-katex 行为一致：先按严格模式解析，
 * 失败时（例如流式输出写到一半）退回不抛错的渲染，以错误色显示源码。
 */
export function typesetMath(tex: string, display: boolean): string | null {
  const output = nativeMath && !display && INLINE_ALGEBRA.test(tex) ? 'mathml' : 'htmlAndMathml'
  const key = `${display ? '1' : '0'}:${output}:${tex}`
  const cached = typesetCache.get(key)
  if (cached !== undefined) return cached

  let html: string | null = null
  try {
    html = katex.renderToString(tex, { displayMode: display, output, throwOnError: true })
  } catch {
    try {
      html = katex.renderToString(tex, {
        displayMode: display,
        throwOnError: false,
        strict: 'ignore',
        errorColor: ERROR_COLOR,
      })
    } catch {
      html = null
    }
  }

  if (html !== null) {
    typesetCache.set(key, html, (key.length + html.length) * 2)
  }
  return html
}

export function clearMathTypesetCache(): void {
  typesetCache.clear()
}
