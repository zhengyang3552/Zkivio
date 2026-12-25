import { listen as nativeListen } from '@tauri-apps/api/event'
import { api } from '../../api/tauri'
import type { ConversationPin } from '../conversationPins'
import { deviceLabels, distinguish } from '../../components/deviceLabels'
import type { ScheduledTasksSnapshot, ScheduledTask } from '../../api/scheduledTaskContracts'
import {
  editorOwner,
  invokeOnEnvironment,
  normalizeShellSnapshot,
  type ConnectionTarget,
  type EnvironmentRegistry,
  type ShellSnapshot,
} from '../../environment-runtime/public/index'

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

type RowOrder = { id: string; updated_at: number; pinned?: boolean | null }
export interface DeviceDirectory {
  environmentId: string
  label: string
  machine?: string
  route?: ConnectionTarget['kind']
  serverVersion?: string
  roundTripMs?: number
  probeFailed?: boolean
  syncFailed?: boolean
  approvalCode?: string
  workspaceWatch?: boolean
  online: boolean
  ready: boolean
  snapshot: ShellSnapshot | null
  snapshotAt?: number
  conversationPins?: Record<string, ConversationPin[]>
  rememberPins?: (pins: Record<string, ConversationPin[]>, rows?: readonly RowOrder[]) => void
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
    invokeOnEnvironment<{
      conversations: {
        id: string; title: string; updated_at: number; created_at: number; archived: boolean; isRunning?: boolean
        agent_runtime?: { kind?: string; externalAgentId?: string; external_agent_id?: string }
        bot_id?: string; project_id?: string; set_id?: string; pinned?: boolean; is_subagent?: boolean; triage?: { unread?: boolean }
      }[]
      runningConversationIds?: string[]
    }>(
      id,
      'chat_get_conversations',
      includeSets ? { offset: 0, limit: 80, sidebar: true } : { offset: 0, limit: 150 },
    ),
    includeSets ? invokeOnEnvironment<{ sets: unknown[] }>(id, 'chat_get_sets', {}) : undefined,
  ])
  const runningSet = new Set(chats.runningConversationIds ?? [])
  return normalizeShellSnapshot({
    sets: sets?.sets,
    projects: projects.projects,
    bots: bots.bots,
    threads: chats.conversations.map(row => ({
      id: row.id, title: row.title, updatedAt: row.updated_at, createdAt: row.created_at, unread: row.triage?.unread,
      isRunning: Boolean(row.isRunning || runningSet.has(row.id)),
      externalAgentId: row.agent_runtime?.kind === 'external'
        ? row.agent_runtime.externalAgentId ?? row.agent_runtime.external_agent_id : undefined,
      botId: row.bot_id, projectId: row.project_id, setId: row.set_id, pinned: row.pinned, archived: row.archived, isSubagent: row.is_subagent,
    })),
  })
}

// One observer per authorized environment, never per route. Only the open
// workbench requests tasks and approvals. A replaced connection retires its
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
    const { entries, states } = registry.getSnapshot()
    const label = deviceLabels(entries)
    publish(entries.flatMap(({ target, machine }) => {
      const device = devices.get(target.environmentId)
      if (!device) return []
      const failure = states?.[target.environmentId]?.lastFailure
      const approvalCode =
        failure &&
        failure._tag === 'ConnectionTransientError' &&
        failure.reason === 'approval-pending'
          ? failure.verificationCode
          : undefined
      return [{ ...device.current(), machine, label: label({ target }), approvalCode }]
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

    // Only the open workbench samples connection details. Never probe from
    // the always-mounted sidebar or tie directory loading to the response.
    let probe: AbortController | undefined
    function measure() {
      if (sidebar || !online || local || !session?.prepared || document.hidden || probe) return
      const request = new AbortController()
      probe = request
      const timeout = setTimeout(() => request.abort(), 6_000)
      const started = performance.now()
      void session.probe(request.signal).then(() => {
        if (retired || request.signal.aborted) return
        data = { ...data, probeFailed: false, roundTripMs: Math.round(performance.now() - started) }
        emit()
      }).catch(() => {
        if (!retired) {
          data = { ...data, probeFailed: true, roundTripMs: undefined }
          emit()
        }
      }).finally(() => {
        clearTimeout(timeout)
        probe = undefined
      })
    }
    if (!sidebar && online) {
      data.route = local ? 'PrimaryLocal' : session?.prepared?.target.kind
      data.serverVersion = session?.prepared?.descriptor?.serverVersion
      if (local && !data.serverVersion) {
        void api.getAppVersion().then(serverVersion => {
          if (retired) return
          data = { ...data, serverVersion }
          emit()
        }).catch(() => {})
      } else if (!local && session?.ready) {
        void session.ready.then(hello => {
          if (retired) return
          data = { ...data, workspaceWatch: !!hello.workspaceWatch }
          emit()
          measure()
        }).catch(() => {})
      }
    }

    // Shell deltas don't contain manual row positions. Read them once per
    // background connection, then prefer the editor's own reads, drag edits,
    // and remote pin-change notifications.
    let pinGeneration = 0
    let requestedPins = false
    let pinRefreshTimer: ReturnType<typeof setTimeout> | undefined
    function requestPins(force = false) {
      if (retired || !data.rememberPins) return
      if (!force && (data.conversationPins || requestedPins)) return
      requestedPins = true
      const gen = ++pinGeneration
      void invokeOnEnvironment<{ success: boolean; pins: Record<string, ConversationPin[]> }>(
        environmentId, 'chat_get_conversation_pins', {},
      ).then(result => {
        if (retired || gen !== pinGeneration) return
        if (result.success && result.pins && (force || !data.conversationPins)) {
          data.rememberPins?.(result.pins)
        }
      }).catch(() => {}) // Older hosts still have usable chronological summaries.
    }
    if (sidebar && online) {
      data.rememberPins = (pins, rows) => {
        if (retired || (!rows && data.conversationPins === pins)) return
        pinGeneration += 1
        // Older shell snapshots can predate the list response. Mirror only
        // its order fields until the next shell publication, never full rows.
        let snapshot = data.snapshot
        if (!local && snapshot && rows?.length) {
          const order = new Map(rows.map(({ id, updated_at, pinned }) => [id, { updatedAt: updated_at, pinned: !!pinned }]))
          snapshot = { ...snapshot, threads: snapshot.threads.map(thread => {
            const fields = order.get(thread.id)
            return fields ? { ...thread, ...fields, pinnedAt: null } : thread
          }) }
        }
        data = { ...data, snapshot, conversationPins: pins }
        emit()
      }
    }
    function acceptSnapshot(snapshot: ShellSnapshot | null, ready: boolean, snapshotAt?: number) {
      if (snapshot && snapshot.bots !== sourceBots) {
        sourceBots = snapshot.bots
        const name = distinguish([...sourceBots])
        displayBots = sourceBots.map(bot => ({ ...bot, name: name(bot.id, bot.name) }))
      }
      data = { ...data, snapshot: snapshot && { ...snapshot, bots: displayBots }, ready, snapshotAt }
      if (ready && data.rememberPins && !data.conversationPins && !requestedPins &&
          snapshot?.threads.some(row => row.projectId || row.setId) && editorOwner(registry) !== environmentId) {
        requestPins(false)
      }
    }

    function updateShell() {
      if (!controller || retired || !enabled) return
      const shell = controller.getState()
      data = { ...data, syncFailed: online && !!shell.error && shell.status !== 'live' }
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
    let localRefreshTimer: ReturnType<typeof setTimeout> | undefined
    const localUnlisteners: Array<() => void> = []
    if (local && online) {
      const scheduleLocalRefresh = () => {
        if (retired || localRefreshTimer !== undefined) return
        localRefreshTimer = setTimeout(() => {
          localRefreshTimer = undefined
          void refresh()
        }, 120)
      }
      const hasNativeTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window
      if (hasNativeTauri) {
        const events = sidebar
          ? ['chat-conversations-changed', 'bots-changed']
          : ['chat-conversations-changed', 'bots-changed', 'scheduled-tasks-changed']
        for (const eventName of events) {
          void nativeListen(eventName, () => scheduleLocalRefresh()).then((unlisten) => {
            if (retired) unlisten()
            else localUnlisteners.push(unlisten)
          }).catch(() => {})
        }
      } else {
        const subscribers = sidebar
          ? [api.onChatConversationsChanged, api.onBotsChanged]
          : [api.onChatConversationsChanged, api.onBotsChanged, api.onScheduledTasksChanged]
        for (const subscribe of subscribers) {
          if (typeof subscribe !== 'function') continue
          void subscribe(() => scheduleLocalRefresh()).then((unlisten) => {
            if (retired) unlisten()
            else localUnlisteners.push(unlisten)
          }).catch(() => {})
        }
      }
    }
    const unsubRemotePins =
      !local && sidebar && online && typeof session?.subscribeFrames === 'function'
        ? session.subscribeFrames((frame) => {
            if (retired || frame.type !== 'shell_event') return
            const ev = typeof frame.event === 'object' && frame.event !== null ? frame.event as Record<string, unknown> : null
            if (!ev || ev.eventType !== 'conversation.patched') return
            const payload = typeof ev.payload === 'object' && ev.payload !== null ? ev.payload as Record<string, unknown> : null
            if (!payload || (!('isPinned' in payload) && !('pinned' in payload))) return
            if (editorOwner(registry) === environmentId) return
            if (pinRefreshTimer !== undefined) clearTimeout(pinRefreshTimer)
            pinRefreshTimer = setTimeout(() => {
              pinRefreshTimer = undefined
              requestPins(true)
            }, 80)
          })
        : undefined
    return {
      current: () => data,
      matches: (nextEnabled: boolean) => enabled === nextEnabled &&
        controller === registry.getShellController(environmentId) &&
        session === registry.getSupervisor(environmentId)?.getSession() &&
        local === registry.isEmbeddedPrimaryLocal(environmentId),
      refresh,
      refreshConnection() {
        if (data.syncFailed) controller?.retrySynchronization()
        measure()
      },
      dispose: () => {
        retired = true
        if (localRefreshTimer !== undefined) clearTimeout(localRefreshTimer)
        if (pinRefreshTimer !== undefined) clearTimeout(pinRefreshTimer)
        unsubRemotePins?.()
        for (const unlisten of localUnlisteners) unlisten()
        probe?.abort()
        unsubscribe?.()
      },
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
    refresh() {
      refresh()
      for (const device of devices.values()) device.refreshConnection()
    },
    dispose() {
      disposed = true
      window.clearInterval(timer)
      document.removeEventListener('visibilitychange', refresh)
      unsubscribe()
      for (const device of devices.values()) device.dispose()
    },
  }
}
