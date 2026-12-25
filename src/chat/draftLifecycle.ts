import { useEffect, useId, useRef } from 'react'
import { dismissNotice, getNotices, notifyError, publishNotice } from '../components/appNoticeStore'
import { confirmDialog } from '../components/dialogQueue'
import type { Lang } from '../components/i18n'

/**
 * Canonical four-phase draft lifecycle contract shared across stateful editors
 * (Automation canvas, Notes, Assistant):
 * - `clean`: no unacknowledged failure or conflict; leaving/navigating is unobstructed
 * - `flushing`: a save flight is actively persisting draft changes
 * - `save_error`: last persistence failed; draft is retained with Retry + Discard escape hatch
 * - `version_conflict`: remote/disk state diverged; requires Load latest or Overwrite decision
 */
export type DraftLifecyclePhase = 'clean' | 'flushing' | 'save_error' | 'version_conflict'

export function deriveDraftLifecyclePhase(status: string): DraftLifecyclePhase {
  if (status === 'saving') return 'flushing'
  if (status === 'conflict') return 'version_conflict'
  if (status === 'error') return 'save_error'
  return 'clean'
}

export function isDraftBlocked(phase: DraftLifecyclePhase): boolean {
  return phase === 'save_error' || phase === 'version_conflict'
}

export interface DraftDiscardPromptOptions {
  lang: Lang
  reason?: 'unsaved' | 'save_error' | 'version_conflict'
  message?: string
  confirmLabel?: string
  cancelLabel?: string
}

/**
 * Guaranteed escape hatch for leaving a dirty, failed, or conflicted draft.
 * Always confirms via `confirmDialog` with `danger: true` before discarding local edits.
 */
export function confirmDiscardDraftExit({
  lang,
  reason = 'unsaved',
  message,
  confirmLabel,
  cancelLabel,
}: DraftDiscardPromptOptions): Promise<boolean> {
  const zh = lang === 'zh'
  const defaultMessage = reason === 'save_error'
    ? (zh
        ? '保存失败。确定放弃未保存的修改并返回列表吗？'
        : 'Saving failed. Discard your unsaved changes and return?')
    : reason === 'version_conflict'
      ? (zh
          ? '草稿与外部更新存在冲突。确定放弃本地修改并返回列表吗？'
          : 'This draft conflicts with external changes. Discard local edits and return?')
      : (zh
          ? '当前有未保存的修改。确定放弃修改并返回吗？'
          : 'You have unsaved changes. Discard them and leave?')
  const defaultConfirm = zh ? '放弃修改并返回' : 'Discard & return'
  const defaultCancel = zh ? '继续编辑' : 'Keep editing'
  return confirmDialog({
    message: message ?? defaultMessage,
    confirmLabel: confirmLabel ?? defaultConfirm,
    cancelLabel: cancelLabel ?? defaultCancel,
    danger: true,
  })
}

export interface DraftConflictDecisionLabels {
  discardAndReturn: string
  loadLatest: string
  overwriteWithDraft: string
  loadLatestConfirm: string
  retrySave: string
}

export function draftLifecycleLabels(lang: Lang): DraftConflictDecisionLabels {
  return lang === 'zh'
    ? {
        discardAndReturn: '放弃修改并返回',
        loadLatest: '加载最新',
        overwriteWithDraft: '以当前草稿覆盖',
        loadLatestConfirm: '加载最新版本将放弃当前未保存的本地修改，确定继续吗？',
        retrySave: '重试保存',
      }
    : {
        discardAndReturn: 'Discard & return',
        loadLatest: 'Load latest',
        overwriteWithDraft: 'Overwrite with draft',
        loadLatestConfirm: 'Loading the latest version will discard your unsaved local edits. Continue?',
        retrySave: 'Retry save',
      }
}

export interface DraftViewPresence {
  /** Register a mounted editor view. */
  attachView: () => () => void
  hasActiveView: () => boolean
  /** Notify the user via global `notifyError` when a background flush fails after unmount. */
  notifyIfUnmounted: (message: string) => void
  /** Adopt an active background notice id in-place when an editor mounts so it never flickers twice. */
  claimBackgroundNoticeId: () => string | null
  /** Dismiss any background error notice once the draft recovers or is discarded. */
  clearBackgroundNotice: () => void
  reset: () => void
}

/**
 * Tracks whether a draft store currently has a mounted editor UI displaying its error state.
 * When a debounced/unmount flush fails after the view unmounts, the store immediately calls
 * `notifyError(message)` so failures are never silent; when the view mounts again,
 * `useDraftErrorNotice` adopts the existing notice id in-place so the user never sees a
 * duplicate leaving/entering toast flicker.
 */
export function createDraftViewPresence(): DraftViewPresence {
  let mountedViews = 0
  let backgroundNoticeId: string | null = null

  const clearBackgroundNotice = () => {
    if (!backgroundNoticeId) return
    dismissNotice(backgroundNoticeId)
    backgroundNoticeId = null
  }

  return {
    attachView() {
      mountedViews += 1
      let detached = false
      return () => {
        if (detached) return
        detached = true
        mountedViews = Math.max(0, mountedViews - 1)
      }
    },
    hasActiveView() {
      return mountedViews > 0
    },
    notifyIfUnmounted(message: string) {
      if (mountedViews > 0) return
      const trimmed = message.trim()
      if (!trimmed) return
      clearBackgroundNotice()
      notifyError(trimmed)
      const posted = [...getNotices()].reverse().find(
        (notice) => notice.tone === 'error' && notice.message === trimmed,
      )
      backgroundNoticeId = posted?.id ?? null
    },
    claimBackgroundNoticeId() {
      const id = backgroundNoticeId
      if (!id) return null
      backgroundNoticeId = null
      return getNotices().some((notice) => notice.id === id) ? id : null
    },
    clearBackgroundNotice,
    reset() {
      mountedViews = 0
      clearBackgroundNotice()
    },
  }
}

/**
 * Publishes an editor's active save/conflict error through the shared notice host,
 * seamlessly adopting any background `notifyError` toast in-place on remount.
 */
export function useDraftErrorNotice(
  presence: DraftViewPresence,
  {
    message,
    tone = 'error',
    actionLabel,
    onAction,
  }: {
    message: string | null | undefined
    tone?: 'error' | 'warning'
    actionLabel?: string
    onAction?: () => void
  },
) {
  const fallbackId = useId()
  const activeIdRef = useRef<string | null>(null)
  const actionRef = useRef(onAction)
  actionRef.current = onAction

  useEffect(() => {
    const trimmed = message?.trim() ?? ''
    if (!trimmed) {
      if (activeIdRef.current) {
        dismissNotice(activeIdRef.current)
        activeIdRef.current = null
      }
      return
    }
    const id = activeIdRef.current ?? presence.claimBackgroundNoticeId() ?? fallbackId
    activeIdRef.current = id
    publishNotice({
      id,
      message: trimmed,
      tone,
      actionLabel,
      onAction: actionLabel ? () => actionRef.current?.() : undefined,
    })
    return () => {
      dismissNotice(id)
      if (activeIdRef.current === id) activeIdRef.current = null
    }
  }, [presence, fallbackId, message, tone, actionLabel])
}
