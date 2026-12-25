import { useLayoutEffect, useSyncExternalStore } from 'react'
import type { EnvironmentRegistry } from './registry'

// The editor route owns a single entity. The catalog and host clients have no
// selection, so links, background actions and history never reconfigure them.
type EditorRoute = {
  owner?: string
  listeners: Set<() => void>
}
const routes = new WeakMap<EnvironmentRegistry, EditorRoute>()

function route(registry: EnvironmentRegistry) {
  let value = routes.get(registry)
  if (!value) {
    value = { listeners: new Set() }
    routes.set(registry, value)
  }
  return value
}

export function editorOwner(registry: EnvironmentRegistry): string {
  return routes.get(registry)?.owner ?? registry.getSnapshot().defaultEnvironmentId
}

export function subscribeEditorOwner(registry: EnvironmentRegistry, fn: () => void) {
  const { listeners } = route(registry)
  listeners.add(fn)
  return () => { listeners.delete(fn) }
}

export function useEditorOwner(registry: EnvironmentRegistry) {
  return useSyncExternalStore(fn => subscribeEditorOwner(registry, fn), () => editorOwner(registry))
}

function available(registry: EnvironmentRegistry, id: string) {
  return registry.getSnapshot().entries.some(entry => entry.enabled && entry.target.environmentId === id)
}

function writeRoute(id: string, hash: string, push = false) {
  const url = new URL(location.href)
  if (id) url.searchParams.set('env', id)
  else url.searchParams.delete('env')
  url.hash = hash
  const path = url.pathname + url.search + url.hash
  if (push) history.pushState(history.state, '', path)
  else history.replaceState(history.state, '', path)
}

function publish(registry: EnvironmentRegistry, id: string) {
  const state = route(registry)
  if (state.owner === id) return
  state.owner = id
  for (const fn of [...state.listeners]) fn()
}

export function openEnvironmentRoute(registry: EnvironmentRegistry, id: string, hash: string) {
  if (!available(registry, id)) throw new Error('Device is unavailable')
  if (editorOwner(registry) === id) {
    route(registry).owner = id
    if (new URL(location.href).searchParams.get('env') !== id) {
      writeRoute(id, location.hash, false)
    }
    if (location.hash !== hash) location.hash = hash
    return
  }
  writeRoute(id, hash, true)
  publish(registry, id)
}

export function installEnvironmentNavigation(registry: EnvironmentRegistry) {
  const restore = () => {
    const requested = new URL(location.href).searchParams.get('env')
    if (requested && available(registry, requested)) {
      publish(registry, requested)
      return
    }
    const snapshot = registry.getSnapshot()
    const fallback = snapshot.defaultEnvironmentId
    // Never replay a missing device's id against another host.
    const ambiguous = !snapshot.primaryLocalEnvironmentId && snapshot.entries.length > 1 &&
      /^#chat[/?]/.test(location.hash)
    writeRoute(available(registry, fallback) ? fallback : '', requested || ambiguous ? '#chat' : location.hash)
    publish(registry, fallback)
  }
  restore()
  const unsubscribe = registry.subscribe(() => {
    if (!available(registry, editorOwner(registry))) restore()
  })
  window.addEventListener('popstate', restore)
  return () => {
    unsubscribe()
    window.removeEventListener('popstate', restore)
  }
}

export function useEnvironmentNavigation(registry: EnvironmentRegistry, enabled: boolean) {
  useLayoutEffect(() => {
    if (enabled) return installEnvironmentNavigation(registry)
  }, [enabled, registry])
}
