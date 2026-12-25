import { createContext, useContext, useEffect, useSyncExternalStore } from 'react'
import { zh, type I18n } from './locales/zh'

export type Lang = 'zh' | 'en'
export type { I18n }

const loadedLocales: Partial<Record<Lang, I18n>> = { zh }
const pendingLoads: Partial<Record<Lang, Promise<I18n>>> = {}
const localeListeners = new Set<() => void>()
let localeVersion = 0

function notifyLocaleListeners() {
  localeVersion += 1
  for (const listener of localeListeners) {
    listener()
  }
}

function subscribeLocale(listener: () => void): () => void {
  localeListeners.add(listener)
  return () => {
    localeListeners.delete(listener)
  }
}

function getLocaleVersion(): number {
  return localeVersion
}

/** Whether the translation table for `lang` is already loaded in memory. */
export function isLocaleLoaded(lang: Lang): boolean {
  return Boolean(loadedLocales[lang])
}

/**
 * Lazily load the translation dictionary for `lang`.
 * - `'zh'` is synchronously bundled and resolves immediately.
 * - `'en'` loads on demand via dynamic `import('./locales/en')` so production
 *   startup does not bundle both dictionaries into `index-*.js`.
 * Concurrent calls for the same locale share one in-flight promise.
 */
export function ensureLocale(lang: Lang): Promise<I18n> {
  const cached = loadedLocales[lang]
  if (cached) return Promise.resolve(cached)
  if (lang !== 'en') return Promise.resolve(zh)
  const pending = pendingLoads.en
  if (pending) return pending

  const request = import('./locales/en')
    .then((mod) => {
      loadedLocales.en = mod.en
      delete pendingLoads.en
      notifyLocaleListeners()
      return mod.en
    })
    .catch((err) => {
      delete pendingLoads.en
      throw err
    })
  pendingLoads.en = request
  return request
}

export const loadLocale = ensureLocale

// Vitest tests synchronously read `i18n.en` and render `<LangContext.Provider value="en">`.
// Vite replaces `import.meta.env.MODE` with `"production"` during `vite build`, so Rollup
// dead-code-eliminates this entire block (including the top-level await) from production bundles.
if (import.meta.env.MODE === 'test') {
  loadedLocales.en = (await import('./locales/en')).en
}

/**
 * Translation lookup table.
 * `'zh'` is always immediately available. Accessing `'en'` before `ensureLocale('en')`
 * resolves triggers lazy loading and returns `'zh'` as a safe fallback until ready.
 */
export const i18n: Readonly<Record<Lang, I18n>> = {
  get zh(): I18n {
    return zh
  },
  get en(): I18n {
    if (loadedLocales.en) return loadedLocales.en
    void ensureLocale('en').catch(() => {})
    return zh
  },
}

/**
 * 应用界面语言。Chat.tsx 拿着 `uiLang` state，在它下面包一层 Provider，
 * 外壳里那二十来个组件（侧栏 / 输入栏 / 顶栏选择器 / 各类右键菜单）就用 useT() 直接取文案。
 * ponytail: 用 Context 而不是给每个组件加 `lang` prop —— 语言是全窗口一份的常量级状态，
 * 一路 prop-drill 下去要改十几处调用点且每加一个组件再改一次。默认 'zh' 兼容未包 Provider
 * 的调用方（Settings / Lens 仍走 i18n[lang] 或 useLocale(lang) 显式取值，不受影响）。
 */
export const LangContext = createContext<Lang>('zh')

export function useLang(): Lang {
  return useContext(LangContext)
}

/**
 * React hook that ensures `lang`'s locale dictionary is loaded and re-renders
 * automatically once an asynchronously loaded locale becomes available.
 */
export function useLocale(lang: Lang): I18n {
  useSyncExternalStore(subscribeLocale, getLocaleVersion, getLocaleVersion)
  useEffect(() => {
    if (!loadedLocales[lang]) {
      void ensureLocale(lang).catch(() => {})
    }
  }, [lang])
  return loadedLocales[lang] ?? zh
}

export function useT(): I18n {
  return useLocale(useContext(LangContext))
}

/** Test-only helper to exercise lazy locale loading paths in Vitest. */
export function __resetLazyLocalesForTest(): void {
  delete loadedLocales.en
  delete pendingLoads.en
  notifyLocaleListeners()
}
