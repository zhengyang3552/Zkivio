export type WindowRole = 'translator' | 'lens' | 'chat' | 'chat-popout' | 'remote-standby'

export interface WindowLocationLike {
  readonly search: string
  readonly hash: string
}

/**
 * Resolve the normalized route path from `?mode=` (when present) or the URL hash,
 * stripping leading `#` and any query suffix.
 */
export function resolveWindowRoutePath(loc: WindowLocationLike): string {
  const modeParam = new URLSearchParams(loc.search).get('mode')?.trim()
  if (modeParam) {
    return modeParam.replace(/^#/, '').split('?')[0].trim()
  }
  const hash = (loc.hash || '').replace(/^#/, '')
  return hash.split('?')[0].trim()
}

/**
 * Unified window-role resolver shared by `main.tsx` and `App.tsx`.
 * Unknown or empty routes default to `'translator'`, matching `<App />`'s fallback view.
 */
export function resolveWindowRole(loc: WindowLocationLike): WindowRole {
  const path = resolveWindowRoutePath(loc)
  if (path === 'chat-popout' || path === 'chat/popout' || path.startsWith('chat/popout/')) {
    return 'chat-popout'
  }
  if (path === 'chat' || path.startsWith('chat/')) {
    return 'chat'
  }
  if (path === 'lens' || path.startsWith('lens/')) {
    return 'lens'
  }
  if (path === 'remote-standby') {
    return 'remote-standby'
  }
  return 'translator'
}

export function getCurrentWindowRole(): WindowRole {
  if (typeof window === 'undefined') return 'translator'
  return resolveWindowRole(window.location)
}

/**
 * Lightweight overlay windows (`#translator`, `#lens`, or empty hash) skip heavy
 * multi-environment runtime bootstrap and the 3 MB model database sync.
 */
export function isLightweightWindowRole(role: WindowRole): boolean {
  return role === 'translator' || role === 'lens'
}

/** Visible chat workspace windows (`chat` and `chat-popout`). */
export function isChatWindowRole(role: WindowRole): boolean {
  return role === 'chat' || role === 'chat-popout'
}

/**
 * Desktop windows that participate in multi-environment routing (`chat`, `chat-popout`,
 * and pre-warmed hidden `remote-standby` chat windows that later navigate to `#chat`).
 */
export function needsDesktopEnvironmentRuntime(role: WindowRole): boolean {
  return role === 'chat' || role === 'chat-popout' || role === 'remote-standby'
}

/**
 * Detect a Kivio Remote Web browser document without eagerly importing the full
 * `remoteBridge.ts` module into lightweight desktop windows.
 */
export function isRemoteWebDocument(): boolean {
  return typeof window !== 'undefined'
    && !('__TAURI_INTERNALS__' in window)
    && Boolean(typeof document !== 'undefined' && document.querySelector('meta[name="kivio-remote-web"]'))
}
