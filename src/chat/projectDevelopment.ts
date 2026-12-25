import { useMemo, useSyncExternalStore } from 'react'
import { environmentView, requireCurrentView, subscribeEnvironmentView, type EnvironmentView } from '../api/environmentView'
import type { ScheduledTaskTarget } from '../api/scheduledTaskContracts'

type ProjectTarget = Extract<ScheduledTaskTarget, { kind: 'newConversation' }>
export const actionKinds = ['setup', 'start', 'verify'] as const
export type ProjectAction = typeof actionKinds[number]
export interface ProjectDevelopment {
  target: ProjectTarget
  worktree: boolean
  actions: Record<ProjectAction, string>
  previewUrl: string
}

export function emptyProjectDevelopment(projectId: string): ProjectDevelopment {
  return {
    target: { kind: 'newConversation', projectId },
    worktree: false,
    actions: { setup: '', start: '', verify: '' },
    previewUrl: '',
  }
}

// These are explicit client choices. In particular, never execute scripts supplied
// by a checkout (including a freshly switched branch) or import them into preferences.
function storageKey(owner: EnvironmentView, projectId: string) {
  return 'kivio.project.development.v1:' + JSON.stringify([owner.environmentId, projectId])
}

const listeners = new Set<() => void>()

function subscribe(listener: () => void) {
  listeners.add(listener)
  window.addEventListener('storage', listener)
  return () => {
    listeners.delete(listener)
    window.removeEventListener('storage', listener)
  }
}

function read(key: string) {
  try {
    return key ? window.localStorage.getItem(key) : null
  } catch {
    return null
  }
}

export function useProjectDevelopment(projectId?: string | null) {
  const owner = useSyncExternalStore(subscribeEnvironmentView, environmentView, environmentView)
  const key = projectId ? storageKey(owner, projectId) : ''
  const raw = useSyncExternalStore(subscribe, () => read(key), () => null)
  return useMemo(() => {
    if (!raw || !projectId || owner !== environmentView()) return null
    try {
      const prefs = JSON.parse(raw) as ProjectDevelopment
      if (prefs.target?.projectId !== projectId || prefs.target.kind !== 'newConversation'
        || typeof prefs.worktree !== 'boolean' || typeof prefs.previewUrl !== 'string'
        || actionKinds.some(kind => typeof prefs.actions?.[kind] !== 'string')) return null
      return prefs
    } catch {
      return null
    }
  }, [raw, projectId, owner])
}

export function saveProjectDevelopment(owner: EnvironmentView, prefs: ProjectDevelopment) {
  requireCurrentView(owner)
  const projectId = prefs.target.projectId
  if (!projectId) throw new Error('Missing project ID')
  const actions = { ...prefs.actions }
  for (const kind of actionKinds) actions[kind] = actions[kind].trim()
  const value = { ...prefs, actions, previewUrl: prefs.previewUrl.trim() }
  const key = storageKey(owner, projectId)
  if (!value.worktree && !value.previewUrl && !value.target.agentRuntime && !actionKinds.some(kind => actions[kind])) {
    window.localStorage.removeItem(key)
  } else {
    window.localStorage.setItem(key, JSON.stringify(value))
  }
  for (const listener of listeners) listener()
}

export function projectActionLabels(zh: boolean) {
  return zh
    ? { setup: '初始化', start: '启动', verify: '验证' }
    : { setup: 'Setup', start: 'Start', verify: 'Verify' }
}
