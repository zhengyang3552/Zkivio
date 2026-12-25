import { withPinnedEnvironmentOwner } from '../../api/environmentIpc'
import {
  environmentScopeKey,
  environmentView,
  subscribeEnvironmentView,
  type EnvironmentView,
} from '../../api/environmentView'
import { api, type Note, type NoteEdit } from '../../api/tauri'
import { createWindowStore } from '../../utils/windowStore'
import { createDraftViewPresence } from '../public/draftLifecycle'

/** Debounce for typing. Leaving the page flushes immediately and does not wait this out. */
export const NOTE_SAVE_DEBOUNCE_MS = 800

export type NoteSaveStatus = 'idle' | 'pending' | 'saving' | 'saved' | 'error' | 'conflict'

/** Editable note plus the save flight. Survives leaving the notes page. */
export interface NoteDraftState {
  /** Last acknowledged server copy. Null when no note is open. */
  note: Note | null
  title: string
  content: string
  folder: string
  status: NoteSaveStatus
  error: string
  /** Bumped when the open note changes, is discarded, or is deleted. */
  session: number
}

const EMPTY: NoteDraftState = {
  note: null,
  title: '',
  content: '',
  folder: '',
  status: 'idle',
  error: '',
  session: 0,
}

interface NoteDraftPartition {
  owner: EnvironmentView
  state: NoteDraftState
  saveTimer: ReturnType<typeof setTimeout> | null
  retiredNoteIds: Set<string>
}

export const noteDraftStore = createWindowStore<NoteDraftState>(EMPTY)
const viewPresence = createDraftViewPresence()

export const noteDraftPresence = viewPresence
export const attachNoteDraftView = viewPresence.attachView

const partitions = new Map<string, NoteDraftPartition>()
let currentScopeKey = environmentScopeKey()

function clearPartitionTimer(partition: NoteDraftPartition | undefined) {
  if (!partition || partition.saveTimer == null) return
  clearTimeout(partition.saveTimer)
  partition.saveTimer = null
}

function ensurePartition(scopeKey = environmentScopeKey(), owner = environmentView()): NoteDraftPartition {
  let partition = partitions.get(scopeKey)
  if (!partition) {
    partition = {
      owner,
      state: { ...EMPTY },
      saveTimer: null,
      retiredNoteIds: new Set<string>(),
    }
    partitions.set(scopeKey, partition)
  } else if (environmentScopeKey(owner) === scopeKey) {
    partition.owner = owner
  }
  return partition
}

function updatePartitionState(
  scopeKey: string,
  recipe: (prev: NoteDraftState) => NoteDraftState,
): NoteDraftState {
  const partition = ensurePartition(scopeKey)
  const next = recipe(partition.state)
  partition.state = next
  if (scopeKey === environmentScopeKey()) {
    noteDraftStore.setState(() => next)
  }
  return next
}

subscribeEnvironmentView(() => {
  const nextKey = environmentScopeKey()
  if (nextKey !== currentScopeKey) {
    const departingKey = currentScopeKey
    const departing = partitions.get(departingKey)
    currentScopeKey = nextKey
    if (departing?.saveTimer != null) {
      clearPartitionTimer(departing)
      void flushNoteDraftForScope(departingKey)
    }
  }
  const active = ensurePartition(nextKey, environmentView())
  noteDraftStore.setState(() => active.state)
})

export function resetNoteDraftStore() {
  for (const partition of partitions.values()) {
    clearPartitionTimer(partition)
    partition.retiredNoteIds.clear()
  }
  partitions.clear()
  currentScopeKey = environmentScopeKey()
  viewPresence.reset()
  noteDraftStore.setState((prev) => ({ ...EMPTY, session: prev.session + 1 }))
}

function isDirty(state: NoteDraftState) {
  const note = state.note
  if (!note) return false
  return state.title !== note.title || state.content !== note.content || state.folder !== note.folder
}

function liveInScope(scopeKey: string, noteId: string, session: number) {
  const partition = partitions.get(scopeKey)
  if (!partition) return false
  return (
    partition.state.session === session &&
    partition.state.note?.id === noteId &&
    !partition.retiredNoteIds.has(noteId)
  )
}

export function showNote(note: Note) {
  const owner = environmentView()
  const scopeKey = environmentScopeKey(owner)
  const partition = ensurePartition(scopeKey, owner)
  clearPartitionTimer(partition)
  partition.retiredNoteIds.delete(note.id)
  viewPresence.clearBackgroundNotice()
  updatePartitionState(scopeKey, (prev) => ({
    note,
    title: note.title,
    content: note.content,
    folder: note.folder,
    status: 'saved',
    error: '',
    session: prev.session + 1,
  }))
}

/** Explicit back. A later save completion must not reopen this draft. */
export function discardNoteDraft() {
  const scopeKey = environmentScopeKey()
  const partition = ensurePartition(scopeKey)
  clearPartitionTimer(partition)
  viewPresence.clearBackgroundNotice()
  updatePartitionState(scopeKey, (prev) => ({ ...EMPTY, session: prev.session + 1 }))
}

export function editNoteDraft(patch: { title?: string; content?: string; folder?: string }) {
  const owner = environmentView()
  const scopeKey = environmentScopeKey(owner)
  const partition = ensurePartition(scopeKey, owner)
  const current = partition.state
  if (!current.note || partition.retiredNoteIds.has(current.note.id)) return
  const title = patch.title ?? current.title
  const content = patch.content ?? current.content
  const folder = patch.folder ?? current.folder
  if (title === current.title && content === current.content && folder === current.folder) return
  const session = current.session
  updatePartitionState(scopeKey, (prev) => {
    if (prev.session !== session || !prev.note) return prev
    return {
      ...prev,
      title,
      content,
      folder,
      status: prev.status === 'saving' ? 'saving' : 'pending',
    }
  })
  clearPartitionTimer(partition)
  partition.saveTimer = setTimeout(() => {
    partition.saveTimer = null
    void flushNoteDraftForScope(scopeKey)
  }, NOTE_SAVE_DEBOUNCE_MS)
}

function acknowledge(scopeKey: string, noteId: string, session: number, edit: NoteEdit, updated: Note) {
  updatePartitionState(scopeKey, (prev) => {
    if (!liveInScope(scopeKey, noteId, session) || !prev.note) return prev
    return {
      ...prev,
      // Untouched fields retain the values the editor currently displays.
      note: {
        ...updated,
        title: edit.title ? updated.title : prev.note.title,
        content: edit.content ? updated.content : prev.note.content,
        folder: edit.folder ? updated.folder : prev.note.folder,
      },
      title: edit.title?.after === prev.title ? updated.title : prev.title,
      content: edit.content?.after === prev.content ? updated.content : prev.content,
      folder: edit.folder?.after === prev.folder ? updated.folder : prev.folder,
      status: 'saving',
    }
  })
}

function markSavedIfClean(scopeKey: string, noteId: string, session: number) {
  if (scopeKey === environmentScopeKey()) viewPresence.clearBackgroundNotice()
  updatePartitionState(scopeKey, (prev) => {
    if (!liveInScope(scopeKey, noteId, session) || isDirty(prev)) return prev
    if (prev.status === 'saved' && prev.error === '') return prev
    return { ...prev, status: 'saved', error: '' }
  })
}

async function writeNoteSession(scopeKey: string, noteId: string, session: number) {
  const partition = partitions.get(scopeKey)
  if (!partition || !liveInScope(scopeKey, noteId, session)) return
  if (!isDirty(partition.state)) {
    markSavedIfClean(scopeKey, noteId, session)
    return
  }
  updatePartitionState(scopeKey, (prev) =>
    liveInScope(scopeKey, noteId, session) ? { ...prev, status: 'saving', error: '' } : prev,
  )
  while (liveInScope(scopeKey, noteId, session)) {
    const snap = partition.state
    if (!isDirty(snap)) {
      markSavedIfClean(scopeKey, noteId, session)
      if (!liveInScope(scopeKey, noteId, session) || isDirty(partition.state)) continue
      return
    }
    const { note, title, content, folder } = snap
    if (!note) return
    const edit: NoteEdit = {}
    if (title !== note.title) edit.title = { before: note.title, after: title }
    if (content !== note.content) edit.content = { before: note.content, after: content }
    if (folder !== note.folder) edit.folder = { before: note.folder, after: folder }
    if (!liveInScope(scopeKey, noteId, session)) return
    try {
      const updated = await withPinnedEnvironmentOwner(partition.owner, () =>
        api.notesUpdate(noteId, edit),
      )
      if (!liveInScope(scopeKey, noteId, session)) return
      acknowledge(scopeKey, noteId, session, edit, updated)
    } catch (err) {
      if (!liveInScope(scopeKey, noteId, session)) return
      const conflict = typeof err === 'object' && err !== null && 'kind' in err && err.kind === 'conflict'
      const message = noteOperationError(err)
      updatePartitionState(scopeKey, (prev) =>
        liveInScope(scopeKey, noteId, session)
          ? { ...prev, status: conflict ? 'conflict' : 'error', error: message }
          : prev,
      )
      if (scopeKey !== environmentScopeKey()) {
        viewPresence.notifyIfUnmounted(message)
      } else {
        viewPresence.notifyIfUnmounted(message)
      }
      return
    }
  }
}

async function drainNote(scopeKey: string, noteId: string, session: number): Promise<boolean> {
  for (;;) {
    await noteDraftStore.run(`note:${scopeKey}:${noteId}`, () =>
      writeNoteSession(scopeKey, noteId, session),
    )
    const partition = partitions.get(scopeKey)
    const after = partition?.state
    if (!partition || !after || after.session !== session || after.note?.id !== noteId) return false
    if (partition.retiredNoteIds.has(noteId) || after.status === 'error' || after.status === 'conflict') {
      return false
    }
    if (!isDirty(after)) return true
  }
}

function flushNoteDraftForScope(scopeKey: string): Promise<boolean> {
  const partition = partitions.get(scopeKey)
  if (!partition) return Promise.resolve(true)
  clearPartitionTimer(partition)
  const start = partition.state
  const noteId = start.note?.id
  if (!noteId) return Promise.resolve(true)
  const session = start.session
  if (!isDirty(start) && start.status !== 'saving') {
    if (start.status !== 'saved') markSavedIfClean(scopeKey, noteId, session)
    return Promise.resolve(true)
  }
  return drainNote(scopeKey, noteId, session)
}

/** Persist the open note until the latest draft is acknowledged, or the save fails. */
export function flushNoteDraft(): Promise<boolean> {
  return flushNoteDraftForScope(environmentScopeKey())
}

/** Rebase the CAS baseline onto the latest disk copy and write the local draft over it. */
export async function overwriteConflictedNoteDraft(): Promise<boolean> {
  const scopeKey = environmentScopeKey()
  const partition = ensurePartition(scopeKey)
  clearPartitionTimer(partition)
  const start = partition.state
  const noteId = start.note?.id
  if (!noteId || start.status !== 'conflict') return false
  const session = start.session
  try {
    const fresh = await withPinnedEnvironmentOwner(partition.owner, () => api.notesRead(noteId))
    if (!liveInScope(scopeKey, noteId, session)) return false
    updatePartitionState(scopeKey, (prev) =>
      liveInScope(scopeKey, noteId, session)
        ? { ...prev, note: fresh, status: 'pending', error: '' }
        : prev,
    )
    return await flushNoteDraftForScope(scopeKey)
  } catch (err) {
    if (!liveInScope(scopeKey, noteId, session)) return false
    const message = noteOperationError(err)
    updatePartitionState(scopeKey, (prev) =>
      liveInScope(scopeKey, noteId, session) ? { ...prev, status: 'error', error: message } : prev,
    )
    viewPresence.notifyIfUnmounted(message)
    return false
  }
}

export function noteOperationError(error: unknown): string {
  if (error instanceof Error) return error.message
  if (typeof error === 'object' && error !== null) {
    if ('message' in error && typeof error.message === 'string') return error.message
    if ('kind' in error && error.kind === 'conflict') return '笔记已被修改 / Note changed on disk'
  }
  return String(error)
}

/**
 * Delete is definitive: an in-flight save may finish its current request, but it
 * cannot reopen the draft or start another write. A failed delete keeps the draft.
 */
export async function settleNoteDelete(noteId: string, remove: () => Promise<void>) {
  const owner = environmentView()
  const scopeKey = environmentScopeKey(owner)
  const partition = ensurePartition(scopeKey, owner)
  partition.retiredNoteIds.add(noteId)
  try {
    await noteDraftStore.run(`note:${scopeKey}:${noteId}`, async () => {})
    await withPinnedEnvironmentOwner(partition.owner, remove)
    partition.retiredNoteIds.delete(noteId)
    if (partition.state.note?.id === noteId) {
      clearPartitionTimer(partition)
      if (scopeKey === environmentScopeKey()) viewPresence.clearBackgroundNotice()
      updatePartitionState(scopeKey, (prev) => ({ ...EMPTY, session: prev.session + 1 }))
    }
  } catch (error) {
    partition.retiredNoteIds.delete(noteId)
    const snap = partition.state
    if (snap.note?.id === noteId && snap.status === 'saving') {
      updatePartitionState(scopeKey, (prev) =>
        prev.note?.id === noteId
          ? { ...prev, status: isDirty(prev) ? 'pending' : 'saved' }
          : prev,
      )
    }
    throw error
  }
}
