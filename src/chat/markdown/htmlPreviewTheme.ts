import { readThemeToken } from '../chatTheme'
import { stripAsciiControlChars } from './markdownUtils'

export interface HtmlThemePalette {
  dark: boolean
  variables: Record<string, string>
  accentSoft: string
}

/**
 * Sanitize a CSS custom property / token value before injecting into `:root{...}`
 * or `<style>` blocks so malformed theme/font tokens can never escape the
 * declaration or `<style>` tag.
 */
export function sanitizeCssTokenValue(value: string): string {
  let cleaned = stripAsciiControlChars(value)
    .replace(/<\/style/gi, '')
    .replace(/\/\*|\*\//g, '')
    .replace(/[{};<>\\]/g, '')
    .trim()
  if ((cleaned.match(/"/g)?.length ?? 0) % 2 !== 0) {
    cleaned = cleaned.replace(/"/g, '')
  }
  if ((cleaned.match(/'/g)?.length ?? 0) % 2 !== 0) {
    cleaned = cleaned.replace(/'/g, '')
  }
  return cleaned.trim()
}

export function readHtmlThemePalette(): HtmlThemePalette {
  const dark = document.documentElement.classList.contains('dark')
  const safeToken = (name: string, fallback: string) => {
    const sanitized = sanitizeCssTokenValue(readThemeToken(name, fallback))
    return sanitized || sanitizeCssTokenValue(fallback)
  }
  const token = (name: string, light: string, darkValue: string) => safeToken(name, dark ? darkValue : light)
  const surface = token('--theme-surface', '#fdfcfa', '#212121')
  const soft = token('--theme-surface-soft', '#f9f8f6', '#262629')
  const muted = token('--theme-surface-muted', '#f4f3f1', '#2a2a2d')
  const border = token('--theme-surface-border', '#e2e1df', '#3a3a40')
  const input = token('--theme-surface-border-strong', '#d2d1cf', '#4e4e56')
  const text = token('--text', '#1d1d1f', '#f0f0f3')
  const mutedText = token('--text-muted', '#737373', '#a1a1aa')
  const accent = token('--accent', '#2f6ff0', '#5c8df7')
  const accentSoft = token('--accent-soft', '#e6efff', '#2a3243')
  const onAccent = token('--text-onaccent', '#ffffff', '#ffffff')
  const danger = token('--danger', '#c4341c', '#ef6a5a')
  const warning = token('--warn', '#c47b16', '#e6a04a')
  const success = token('--success', '#10b981', '#10b981')
  const info = '#3b82f6'
  const charts = dark
    ? ['#2dd4bf', '#fbbf24', '#c084fc', '#fb7185', '#a3e635']
    : ['#0d9488', '#d97706', '#9333ea', '#e11d48', '#65a30d']
  const sans = safeToken('--font-sans', 'system-ui,-apple-system,"Segoe UI",sans-serif')
  const mono = safeToken('--font-mono', 'ui-monospace,Menlo,Consolas,monospace')
  const variables: Record<string, string> = {
    '--background': surface,
    '--foreground': text,
    '--muted': muted,
    '--muted-foreground': mutedText,
    '--card': soft,
    '--card-foreground': text,
    '--popover': surface,
    '--popover-foreground': text,
    '--secondary': muted,
    '--secondary-foreground': text,
    '--border': border,
    '--input': input,
    '--ring': accent,
    '--primary': accent,
    '--primary-foreground': onAccent,
    '--accent': accent,
    '--accent-foreground': onAccent,
    '--destructive': danger,
    '--destructive-foreground': onAccent,
    '--warning': warning,
    '--warning-foreground': dark ? '#fbbf24' : '#92400e',
    '--success': success,
    '--success-foreground': dark ? '#34d399' : '#047857',
    '--info': info,
    '--info-foreground': dark ? '#60a5fa' : '#1d4ed8',
    '--code-background': muted,
    '--code-foreground': text,
    '--chart-1': accent,
    '--chart-2': charts[0],
    '--chart-3': charts[1],
    '--chart-4': charts[2],
    '--chart-5': charts[3],
    '--chart-6': charts[4],
    '--radius': '0.625rem',
    '--font-sans': sans,
    '--font-mono': mono,
  }
  return { dark, variables, accentSoft }
}

export function htmlThemeCss(): string {
  const { dark, variables, accentSoft } = readHtmlThemePalette()
  const vars = Object.entries(variables)
    .map(([key, value]) => `${key}:${sanitizeCssTokenValue(value)};`)
    .join('')
  const safeAccentSoft = sanitizeCssTokenValue(accentSoft)
  return `:root{color-scheme:${dark ? 'dark' : 'light'};${vars}}`
    + `html{box-sizing:border-box;margin:0;padding:8px;background:transparent}body{margin:0;background:transparent;color:var(--foreground);font:14px/1.6 var(--font-sans);overflow-wrap:anywhere}a{color:var(--accent)}::selection{background:${safeAccentSoft}}`
}

export function themedFrameUrl(src: string): string {
  let binary = ''
  for (const byte of new TextEncoder().encode(htmlThemeCss())) binary += String.fromCharCode(byte)
  const encoded = btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '')
  return `${src.split('#', 1)[0]}#kivio-theme=${encoded}`
}
