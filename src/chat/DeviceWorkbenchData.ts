import { deviceLabels, distinguish } from '../components/deviceLabels'
import type { ScheduledTasksSnapshot, ScheduledTask } from '../api/scheduledTaskContracts'
import {
  invokeOnEnvironment,
  normalizeShellSnapshot,
  type EnvironmentRegistry,
  type ShellSnapshot,
} from '../environment-runtime/public/index'

export interface PendingInteraction {
  conversationId: string
  runId: string
  interactionId: string
  kind: 'approval' | 'consent' | 'input'
}

export type DeviceTask = Pick<ScheduledTask, 'id' | 'name' | 'enabled' | 'lastRunStatus' | 'status'> & {
  live?: 'running' | 'queued'
  schedule?: Exclude<ScheduledTask['schedule'], { kind: 'fileWatch' }> | { kind: 'fileWatch' }
}

export interface DeviceDirectory {
  environmentId: string
  label: string
  machine?: string
  online: boolean
  ready: boolean
  snapshot: ShellSnapshot | null
  snapshotAt?: number
  pending: PendingInteraction[]
  tasks: DeviceTask[]
  loading: boolean
  partial: boolean
}

function compactTasks({ tasks, liveRuns }: ScheduledTasksSnapshot): DeviceTask[] {
  const status = new Map<string, 'running' | 'queued'>()
  for (const run of liveRuns) {
    if (run.status === 'running') status.set(run.taskId, 'running')
    if (run.status === 'queued' && !status.has(run.taskId)) status.set(run.taskId, 'queued')
  }
  return tasks.map(({ id, name, enabled, status: state, lastRunStatus, schedule }) => ({
    id, name, enabled, status: state, lastRunStatus, live: status.get(id),
    // Event summaries only need the trigger kind, never filters or local paths.
    schedule: schedule?.kind === 'webhook' || schedule?.kind === 'fileWatch' ? { kind: schedule.kind } : schedule,
  }))
}

// Only the embedded desktop host lacks a shell subscription. Its catalog IPC
// returns snake_case rows. Keep previews, task prompts and tool inputs out of this view.
async function embeddedSnapshot(id: string, includeSets: boolean) {
  const [projects, bots, chats, sets] = await Promise.all([
    invokeOnEnvironment<{ projects: unknown[] }>(id, 'chat_get_projects', {}),
    invokeOnEnvironment<{ bots: unknown[] }>(id, 'bots_get_snapshot', {}),
    invokeOnEnvironment<{ conversations: {
      id: string; title: string; updated_at: number; created_at: number; archived: boolean
      bot_id?: string; project_id?: string; set_id?: string; pinned?: boolean; is_subagent?: boolean; triage?: { unread?: boolean }
    }[] }>(id, 'chat_get_conversations', { offset: 0, limit: 150 }),
    includeSets ? invokeOnEnvironment<{ sets: unknown[] }>(id, 'chat_get_sets', {}) : undefined,
  ])
  return normalizeShellSnapshot({
    sets: sets?.sets,
    projects: projects.projects,
    bots: bots.bots,
    threads: chats.conversations.map(row => ({
      id: row.id, title: row.title, updatedAt: row.updated_at, createdAt: row.created_at, unread: row.triage?.unread,
      botId: row.bot_id, projectId: row.project_id, setId: row.set_id, pinned: row.pinned, archived: row.archived, isSubagent: row.is_subagent,
    })),
  })
}

// One observer per authorized environment, never per route. Only the open
// workbench requests supplementary data. A replaced connection retires its
// observer synchronously, including any outstanding reads.
export function observeDeviceWorkbench(
  registry: EnvironmentRegistry,
  publish: (rows: DeviceDirectory[]) => void,
  mode: 'workbench' | 'sidebar' = 'workbench',
) {
  const sidebar = mode === 'sidebar'
  const devices = new Map<string, ReturnType<typeof observe>>()
  let disposed = false
  const emit = () => {
    if (disposed) return
    const { entries } = registry.getSnapshot()
    const label = deviceLabels(entries)
    publish(entries.flatMap(({ target, machine }) => {
      const device = devices.get(target.environmentId)
      return device ? [{ ...device.current(), machine, label: label({ target }) }] : []
    }))
  }

  function observe(environmentId: string, enabled: boolean) {
    const controller = registry.getShellController(environmentId)
    const session = registry.getSupervisor(environmentId)?.getSession()
    const local = registry.isEmbeddedPrimaryLocal(environmentId)
    const online = enabled && (local || !!session)
    let retired = false
    let refreshing = false
    let sourceBots: ShellSnapshot['bots'] | undefined
    let displayBots: ShellSnapshot['bots'] = []
    let data: DeviceDirectory = {
      environmentId, label: '', online, ready: false, snapshot: null,
      pending: [], tasks: [], loading: online, partial: false,
    }

    function acceptSnapshot(snapshot: ShellSnapshot | null, ready: boolean, snapshotAt?: number) {
      if (snapshot && snapshot.bots !== sourceBots) {
        sourceBots = snapshot.bots
        const name = distinguish([...sourceBots])
        displayBots = sourceBots.map(bot => ({ ...bot, name: name(bot.id, bot.name) }))
      }
      data = { ...data, snapshot: snapshot && { ...snapshot, bots: displayBots }, ready, snapshotAt }
    }

    function updateShell() {
      if (!controller || retired || !enabled) return
      const shell = controller.getState()
      acceptSnapshot(shell.snapshot, online && shell.status === 'live', controller.getSnapshotTime())
    }
    updateShell()
    const unsubscribe = controller?.subscribe(() => {
      updateShell()
      emit()
    })

    async function refresh() {
      if (!online || retired || refreshing || document.hidden) return
      if (sidebar && !local) return // Remote catalogs already receive shell deltas.
      refreshing = true
      if (sidebar) {
        try {
          const snapshot = await embeddedSnapshot(environmentId, true)
          if (!retired) acceptSnapshot(snapshot, true, Date.now())
        } catch {
          data = { ...data, ready: false }
        } finally {
          refreshing = false
          if (!retired) emit()
        }
        return
      }
      const [pending, tasks, catalog] = await Promise.allSettled([
        invokeOnEnvironment<PendingInteraction[]>(environmentId, 'device_pending_interactions', {}),
        invokeOnEnvironment<ScheduledTasksSnapshot>(environmentId, 'scheduled_tasks_snapshot', {}).then(compactTasks),
        local ? embeddedSnapshot(environmentId, false) : undefined,
      ])
      refreshing = false
      if (retired) return
      if (local) {
        if (catalog.status === 'fulfilled' && catalog.value) acceptSnapshot(catalog.value, true, Date.now())
        else data.ready = false
      }
      data = {
        ...data,
        pending: pending.status === 'fulfilled' ? pending.value : [],
        tasks: tasks.status === 'fulfilled' ? tasks.value : [],
        loading: false,
        partial: pending.status === 'rejected' || tasks.status === 'rejected' || catalog.status === 'rejected',
      }
      emit()
    }
    void refresh()
    return {
      current: () => data,
      matches: (nextEnabled: boolean) => enabled === nextEnabled &&
        controller === registry.getShellController(environmentId) &&
        session === registry.getSupervisor(environmentId)?.getSession() &&
        local === registry.isEmbeddedPrimaryLocal(environmentId),
      refresh,
      dispose: () => { retired = true; unsubscribe?.() },
    }
  }

  function reconcile() {
    const snapshot = registry.getSnapshot()
    const remaining = new Set(devices.keys())
    for (const { target, enabled } of snapshot.entries) {
      const id = target.environmentId
      if (sidebar && (!enabled || snapshot.states[id]?.phase === 'blocked')) continue
      remaining.delete(id)
      const previous = devices.get(id)
      const allowed = enabled && snapshot.states[id]?.phase !== 'blocked'
      if (previous?.matches(allowed)) continue
      previous?.dispose()
      devices.set(id, observe(id, allowed))
    }
    for (const id of remaining) {
      devices.get(id)?.dispose()
      devices.delete(id)
    }
    emit()
  }

  const refresh = () => { for (const device of devices.values()) void device.refresh() }
  const unsubscribe = registry.subscribe(reconcile)
  reconcile()
  const timer = window.setInterval(refresh, sidebar ? 30_000 : 8_000)
  document.addEventListener('visibilitychange', refresh)
  return {
    refresh,
    dispose() {
      disposed = true
      window.clearInterval(timer)
      document.removeEventListener('visibilitychange', refresh)
      unsubscribe()
      for (const device of devices.values()) device.dispose()
    },
  }
}
