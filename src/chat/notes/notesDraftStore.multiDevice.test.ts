import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { bindDesktopIpc } from '../../api/environmentIpc'
import { selectEnvironmentView } from '../../api/environmentView'
import type { Note } from '../../api/tauri'
import {
  editNoteDraft,
  noteDraftStore,
  resetNoteDraftStore,
  showNote,
} from './notesDraftStore'

const noteOnA: Note = {
  id: 'note-a',
  title: 'Host A Note',
  content: 'initial-a',
  folder: '',
  origin: 'manual',
  createdAt: '2026-01-01T00:00:00Z',
  updatedAt: '2026-01-01T00:00:00Z',
}

describe('notesDraftStore multi-device partitioning', () => {
  let unbindIpc: (() => void) | undefined

  beforeEach(() => {
    vi.useFakeTimers()
    selectEnvironmentView('env-local', true)
    resetNoteDraftStore()
  })

  afterEach(() => {
    unbindIpc?.()
    unbindIpc = undefined
    resetNoteDraftStore()
    selectEnvironmentView('', true)
    vi.useRealTimers()
  })

  it('flushes departing environment draft to its original pinned environment and isolates partitions across A -> B -> A', async () => {
    const dispatched: Array<{
      cmd: string
      args: unknown
      ownerId: string | undefined
      pinnedOwner: boolean | undefined
    }> = []

    unbindIpc = bindDesktopIpc({
      invoke: async (cmd, args, _options, owner, pinnedOwner) => {
        dispatched.push({
          cmd,
          args,
          ownerId: owner?.environmentId,
          pinnedOwner,
        })
        return {
          ...noteOnA,
          content: 'edited-on-a',
          updatedAt: '2026-01-01T00:01:00Z',
        }
      },
      isEmbedded: () => false,
      subscribeRemoteChat: () => {},
      listen: vi.fn(),
      convertFileSrc: (p) => p,
    })

    // 1. Open and edit a note on Remote Environment A (`env-a`).
    selectEnvironmentView('env-a', false)
    showNote(noteOnA)
    editNoteDraft({ content: 'edited-on-a' })
    expect(noteDraftStore.getSnapshot().status).toBe('pending')

    // 2. Switch immediately to Remote Environment B (`env-b`) BEFORE the 800ms debounce expires!
    selectEnvironmentView('env-b', false)

    // Environment B immediately sees its own clean empty partition (zero draft bleed from A!).
    expect(noteDraftStore.getSnapshot().note).toBeNull()
    expect(noteDraftStore.getSnapshot().content).toBe('')

    // Flush microtasks: departing Environment A's draft MUST be saved to `env-a` with `pinnedOwner: true`!
    await vi.advanceTimersByTimeAsync(10)
    expect(dispatched).toEqual([
      {
        cmd: 'notes_update',
        args: {
          id: 'note-a',
          edit: { content: { before: 'initial-a', after: 'edited-on-a' } },
        },
        ownerId: 'env-a',
        pinnedOwner: true,
      },
    ])

    // 3. Switching back to Environment A restores Environment A's saved partition intact!
    selectEnvironmentView('env-a', false)
    expect(noteDraftStore.getSnapshot().note?.id).toBe('note-a')
    expect(noteDraftStore.getSnapshot().content).toBe('edited-on-a')
    expect(noteDraftStore.getSnapshot().status).toBe('saved')
  })
})
