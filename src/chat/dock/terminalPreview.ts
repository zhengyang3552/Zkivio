import { useSyncExternalStore } from 'react'
import { environmentView, subscribeEnvironmentView, type EnvironmentView } from '../../api/environmentView'

// Suggestions are window-local. Store only a loopback origin, never PTY text,
// application paths, credentials, query strings or fragments.
const hints = new Map<string, { sessionId: string; origin: string }>()
const listeners = new Set<() => void>()
const subscribe = (listener: () => void) => {
  listeners.add(listener)
  return () => { listeners.delete(listener) }
}
const scopeKey = (owner: EnvironmentView, workdir: string, conversationId: string | null) =>
  JSON.stringify([owner.environmentId, workdir, conversationId])

export function useTerminalPreviewUrl(workdir: string, conversationId: string | null): string | undefined {
  const owner = useSyncExternalStore(subscribeEnvironmentView, environmentView, environmentView)
  const key = scopeKey(owner, workdir, conversationId)
  return useSyncExternalStore(subscribe, () => hints.get(key)?.origin, () => undefined)
}

export function forgetTerminalPreview(owner: EnvironmentView, workdir: string, conversationId: string | null, sessionId: string) {
  const key = scopeKey(owner, workdir, conversationId)
  if (hints.get(key)?.sessionId !== sessionId) return
  hints.delete(key)
  for (const listener of listeners) listener()
}

// ANSI color runs can split the URL. Do not interpret hidden OSC payloads as
// displayed URLs. A page boundary alone is never a valid end of a port.
// eslint-disable-next-line no-control-regex -- ESC and BEL delimit ANSI terminal instructions.
const ansi = /\u001b(?:\[[0-?]*[ -/]*[@-~]|\][^\u0007\u001b]*(?:\u0007|\u001b\\|$))/g
const loopback = /(?:^|[\s(<"'“])((?:http|https):\/\/(?:localhost|127\.0\.0\.1|\[::1\]):(\d{1,5}))(?=[\s/?#)>"'”])/gi
const MAX_LINE = 4096

export function terminalPreviewReader(owner: EnvironmentView, workdir: string, conversationId: string | null, sessionId: string) {
  const key = scopeKey(owner, workdir, conversationId)
  const decoder = new TextDecoder()
  let pending = ''
  return (bytes: Uint8Array, truncated: boolean) => {
    if (environmentView() !== owner) return
    if (truncated) {
      pending = ''
      decoder.decode()
    }
    const text = pending + decoder.decode(bytes, { stream: true })
    const end = Math.max(text.lastIndexOf('\n'), text.lastIndexOf('\r')) + 1
    pending = text.length - end > MAX_LINE ? '' : text.slice(end)
    if (!text.includes('://') && !text.includes('\x1b')) return
    let origin: string | undefined
    for (const match of text.replace(ansi, '').matchAll(loopback)) {
      if (Number(match[2]) > 0 && Number(match[2]) <= 65535) origin = new URL(match[1]).origin
    }
    if (!origin) return
    const previous = hints.get(key)
    if (previous?.origin === origin && previous.sessionId === sessionId) return
    hints.delete(key)
    hints.set(key, { sessionId, origin })
    if (hints.size > 64) hints.delete(hints.keys().next().value!)
    for (const listener of listeners) listener()
  }
}
