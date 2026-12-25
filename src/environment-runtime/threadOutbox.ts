import { UnconfirmedCommandError } from '../api/environmentContracts'
import type { EnvironmentId } from './model'
import type { EnvironmentRpcSession } from './session'
import { isThreadConfirmedDeletedInShell, type ShellSnapshot } from './shellReducer'
import {
  shellCommandHistoryInvalidated,
  type EnvironmentShellStatus,
  type ShellCommandDispatch,
  type ShellCommandHistory,
} from './shellState'

export const THREAD_OUTBOX_MAX_RETRY_DELAY_MS = 16_000

export function threadOutboxRetryDelayMs(attempt: number): number {
  return Math.min(1_000 * 2 ** Math.max(0, attempt - 1), THREAD_OUTBOX_MAX_RETRY_DELAY_MS)
}

export type ThreadOutboxDeliveryAction = 'wait' | 'remove' | 'send'
export type ThreadFamilyReadState = 'pending' | 'settled'

/**
 * Decides whether a queued ThreadOutbox item should wait, be removed (already settled),
 * or be sent now:
 * - Queued thread creations MUST wait until `environmentConnected && shellStatus === 'live'`:
 *   an unsynchronized cached list can hide an already-delivered creation, causing duplicate creation!
 * - Non-creation commands respect the Partial-Snapshot Guard (`familyRead`): if a thread is absent
 *   from the trimmed shell (e.g. an idle subagent or >25 older settled thread), it waits until
 *   `familyRead === 'settled'` confirms deletion rather than dropping the user's message!
 */
export function resolveThreadOutboxDeliveryAction(input: {
  readonly isCreation: boolean
  readonly threadExists: boolean
  readonly shellStatus: EnvironmentShellStatus
  readonly environmentConnected: boolean
  readonly familyRead?: ThreadFamilyReadState
}): ThreadOutboxDeliveryAction {
  if (input.isCreation) {
    if (input.threadExists) {
      return 'remove'
    }
    return input.environmentConnected && input.shellStatus === 'live' ? 'send' : 'wait'
  }
  if (!input.threadExists) {
    return input.shellStatus === 'live' &&
      (input.familyRead === undefined || input.familyRead === 'settled')
      ? 'remove'
      : 'wait'
  }
  return input.environmentConnected ? 'send' : 'wait'
}

export function shouldRetryThreadOutboxDelivery(error: unknown): boolean {
  if (error instanceof UnconfirmedCommandError) return true
  if (typeof error === 'object' && error !== null && '_tag' in error) {
    const tag = (error as { _tag: unknown })._tag
    if (tag === 'ConnectionBlockedError') return false
    if (tag === 'ConnectionTransientError') return true
  }
  const message =
    error instanceof Error
      ? error.message
      : typeof error === 'string'
        ? error
        : ''
  return /(?:network|timeout|disconnect|fetch|socket|offline|econnrefused|502|503|504)/i.test(
    message,
  )
}

export interface ThreadOutboxEntry {
  readonly commandId: string
  readonly environmentId: EnvironmentId
  readonly threadId: string
  readonly isCreation: boolean
  readonly cmd: string
  readonly args: Record<string, unknown>
  readonly createdAt: number
  readonly attempts: number
  readonly status: 'queued' | 'sending' | 'acknowledged' | 'failed'
  readonly resultSequence?: number
  readonly dispatched?: ShellCommandDispatch
  readonly lastError?: string
}

function generateCommandId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID()
  }
  return `cmd-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`
}

export class ThreadOutboxStore {
  private entries: ThreadOutboxEntry[] = []
  private readonly retryTimers = new Map<
    string,
    { readonly timer: ReturnType<typeof setTimeout>; readonly session: EnvironmentRpcSession }
  >()
  private readonly listeners = new Set<() => void>()

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  private notify(): void {
    for (const listener of this.listeners) listener()
  }

  getEntries(): ReadonlyArray<ThreadOutboxEntry> {
    return this.entries
  }

  enqueue(input: {
    readonly commandId?: string
    readonly environmentId: EnvironmentId
    readonly threadId: string
    readonly isCreation: boolean
    readonly cmd: string
    readonly args: Record<string, unknown>
  }): ThreadOutboxEntry {
    const commandId = input.commandId ?? generateCommandId()
    const existing = this.entries.find((e) => e.commandId === commandId)
    if (existing) {
      if (
        existing.environmentId !== input.environmentId ||
        existing.threadId !== input.threadId ||
        existing.cmd !== input.cmd ||
        existing.isCreation !== input.isCreation ||
        JSON.stringify(existing.args) !== JSON.stringify(input.args)
      ) {
        throw new Error('同一命令编号不能用于不同的设备、目标或内容。')
      }
      return existing
    }

    const entry: ThreadOutboxEntry = {
      commandId,
      environmentId: input.environmentId,
      threadId: input.threadId,
      isCreation: input.isCreation,
      cmd: input.cmd,
      args: structuredClone(input.args),
      createdAt: Date.now(),
      attempts: 0,
      status: 'queued',
    }
    this.entries = [...this.entries, entry]
    this.notify()
    return entry
  }

  remove(commandId: string): void {
    const scheduled = this.retryTimers.get(commandId)
    if (scheduled !== undefined) {
      clearTimeout(scheduled.timer)
      this.retryTimers.delete(commandId)
    }
    const next = this.entries.filter((e) => e.commandId !== commandId)
    if (next.length === this.entries.length) return
    this.entries = next
    this.notify()
  }

  /**
   * Reconciles acknowledged receipts against shell sequence advancement & snapshot rewinds:
   * - If `snapshot.snapshotSequence >= entry.resultSequence` and not invalidated, removes the receipt.
   * - If `shellCommandHistoryInvalidated` detects a snapshot rewind before the receipt landed in
   *   the authoritative snapshot, re-queues the entry (`status: 'queued'`) with the same `commandId`
   *   for a read-only status check. Rewinding a view cannot authorize a second write.
   */
  reconcileWithShell(input: {
    readonly environmentId: EnvironmentId
    readonly snapshot: ShellSnapshot | null
    readonly removedAt: ReadonlyMap<string, number>
    readonly shellStatus: EnvironmentShellStatus
    readonly commandHistory?: ShellCommandHistory
  }): void {
    let changed = false
    const next: ThreadOutboxEntry[] = []

    for (const entry of this.entries) {
      if (entry.environmentId !== input.environmentId) {
        next.push(entry)
        continue
      }

      if (entry.status === 'acknowledged') {
        if (shellCommandHistoryInvalidated(entry.dispatched, input.commandHistory)) {
          next.push({
            ...entry,
            status: 'queued',
            dispatched: undefined,
            resultSequence: undefined,
          })
          changed = true
          continue
        }
        if (
          input.snapshot &&
          entry.resultSequence !== undefined &&
          input.snapshot.snapshotSequence >= entry.resultSequence
        ) {
          changed = true
          continue
        }
      }

      next.push(entry)
    }

    if (changed) {
      this.entries = next
      this.notify()
    }
  }

  async flushEnvironment(input: {
    readonly environmentId: EnvironmentId
    readonly session: EnvironmentRpcSession | null
    readonly snapshot: ShellSnapshot | null
    readonly removedAt: ReadonlyMap<string, number>
    readonly shellStatus: EnvironmentShellStatus
    readonly commandHistory?: ShellCommandHistory
    readonly directThreadReadStatus?: (threadId: string) => 'pending' | 'found' | 'settled-missing' | undefined
  }, lookupId?: string): Promise<void> {
    if (input.session && input.session.prepared.environmentId !== input.environmentId) return
    if (!lookupId) this.reconcileWithShell(input)
    const connected = input.session !== null

    for (const entry of [...this.entries]) {
      if (lookupId && (entry.commandId !== lookupId || !entry.attempts)) continue
      if (entry.environmentId !== input.environmentId || entry.status !== 'queued') continue
      // Another flush or cancellation can overtake this loop while it awaits an earlier entry.
      if (!this.entries.includes(entry)) continue
      const scheduledRetry = this.retryTimers.get(entry.commandId)
      if (scheduledRetry) {
        if (!lookupId && input.session && scheduledRetry.session !== input.session) {
          clearTimeout(scheduledRetry.timer)
          this.retryTimers.delete(entry.commandId)
        } else {
          continue
        }
      }

      const inSnapshot =
        input.snapshot?.threads.some((t) => t.id === entry.threadId) === true ||
        input.snapshot?.archivedThreads.some((t) => t.id === entry.threadId) === true
      const directStatus = input.directThreadReadStatus?.(entry.threadId)
      const confirmedDeleted = isThreadConfirmedDeletedInShell({
        snapshot: input.snapshot,
        removedAt: input.removedAt,
        threadId: entry.threadId,
        directReadStatus: directStatus,
      })
      const threadExists = inSnapshot || directStatus === 'found'
      const familyRead: ThreadFamilyReadState | undefined = entry.isCreation
        ? undefined
        : confirmedDeleted
          ? 'settled'
          : 'pending'

      const action = resolveThreadOutboxDeliveryAction({
        isCreation: entry.isCreation,
        threadExists,
        shellStatus: input.shellStatus,
        environmentConnected: connected,
        familyRead,
      })

      if (action === 'remove') {
        this.remove(entry.commandId)
        continue
      }
      if (action === 'wait' || !input.session) {
        continue
      }

      const activeSession = input.session
      const attemptNum = entry.attempts + 1
      const sending: ThreadOutboxEntry = { ...entry, status: 'sending', attempts: attemptNum }
      this.entries = this.entries.map((current) => current === entry ? sending : current)
      this.notify()
      if (!this.entries.includes(sending)) continue

      try {
        const lookup = entry.attempts > 0
        if (lookup && activeSession.prepared?.descriptor?.capabilities.commandStatusLookup !== true) {
          throw new Error('提交结果待确认，请在原设备核对后再操作。')
        }
        const res = await activeSession.invokeRpc<Record<string, unknown> | null>(
          lookup ? 'kivio_command_status' : entry.cmd,
          lookup ? { cmd: entry.cmd, args: entry.args, commandId: entry.commandId } : entry.args,
          lookup ? undefined : { commandId: entry.commandId },
        )
        if (!this.entries.includes(sending)) continue
        const resultSequence =
          res && typeof res === 'object' && typeof res.resultSequence === 'number'
            ? res.resultSequence
            : res && typeof res === 'object' && typeof res.sequence === 'number'
              ? res.sequence
              : undefined

        if (
          resultSequence !== undefined &&
          (!input.snapshot || input.snapshot.snapshotSequence < resultSequence)
        ) {
          this.updateEntry(entry.commandId, {
            status: 'acknowledged',
            resultSequence,
            dispatched: { session: activeSession, history: input.commandHistory },
          })
        } else {
          this.remove(entry.commandId)
        }
      } catch (err) {
        if (!this.entries.includes(sending)) continue
        if (
          attemptNum < 4 &&
          activeSession.prepared?.descriptor?.capabilities.commandStatusLookup === true &&
          shouldRetryThreadOutboxDelivery(err)
        ) {
          const delay = threadOutboxRetryDelayMs(attemptNum)
          const timer = setTimeout(() => {
            if (this.retryTimers.get(entry.commandId)?.timer === timer) {
              this.retryTimers.delete(entry.commandId)
            }
            // Do not send a newer command through this old session or snapshot.
            void this.flushEnvironment(input, entry.commandId)
          }, delay)
          this.retryTimers.set(entry.commandId, { timer, session: activeSession })
          this.updateEntry(entry.commandId, {
            status: 'queued',
            lastError: err instanceof Error ? err.message : String(err),
          })
        } else {
          this.updateEntry(entry.commandId, {
            status: 'failed',
            lastError: err instanceof Error ? err.message : String(err),
          })
        }
      }
    }
  }

  private updateEntry(commandId: string, patch: Partial<ThreadOutboxEntry>): void {
    this.entries = this.entries.map((entry) =>
      entry.commandId === commandId ? { ...entry, ...patch } : entry,
    )
    this.notify()
  }

  dispose(): void {
    for (const scheduled of this.retryTimers.values()) clearTimeout(scheduled.timer)
    this.retryTimers.clear()
    this.entries = []
    this.listeners.clear()
  }
}
