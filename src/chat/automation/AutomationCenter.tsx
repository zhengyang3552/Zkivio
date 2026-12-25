import { lazy, Suspense, useCallback, useEffect, useRef, useState, type ReactNode } from 'react'
import { open as openDialog } from '../../api/environmentDialog'
import { api, isTauriRuntime } from '../../api/tauri'
import { useLang, useT } from '../../components/i18n'
import { automationHash, getRouteAutomationId, setHash } from '../public/routes'
import {
  confirmDiscardDraftExit,
  deriveDraftLifecyclePhase,
  draftLifecycleLabels,
  isDraftBlocked,
} from '../public/draftLifecycle'
import { automationApi } from './api'
import type { AutomationEditorSaveStatus } from './AutomationEditor'

const AutomationEditor = lazy(() =>
  import('./AutomationEditor').then((module) => ({ default: module.AutomationEditor })),
)
import { AutomationList } from './AutomationList'
import { createBlankAutomation } from './graph'
import type { Automation, AutomationMeta } from '../../api/automationContracts'
import { confirmDialog } from '../../components/dialogQueue'
import { notifyError } from '../../components/appNoticeStore'
import { useWindowStore } from '../../utils/windowStore'
import {
  attachAutomationDraftView,
  automationDraftStore,
  discardAutomationDraft,
  flushAutomationDraft,
  deleteAutomationDraft,
  forgetAutomationDraft,
  markAutomationConflict,
  showAutomation,
  stageAutomationDraft,
} from './automationDraftStore'

let automationNavigation = 0

function claimAutomationNavigation() {
  automationNavigation += 1
  return automationNavigation
}

function automationNavigationCurrent(request: number) {
  return request === automationNavigation
}

// 一次读取只能落回它出发时的草稿。编辑会换成新对象，保存成功会推进 savedEpoch；
// 这两件事都会让草稿重新变干净，不能再只看当前的 dirty / saving。
type DraftReadBaseline = {
  session: number
  draft: Automation | null
  savedEpoch: number
}

function captureDraftReadBaseline(): DraftReadBaseline {
  const snap = automationDraftStore.getSnapshot()
  return { session: snap.session, draft: snap.draft, savedEpoch: snap.savedEpoch }
}

function draftReadMoved(baseline: DraftReadBaseline) {
  const latest = automationDraftStore.getSnapshot()
  return latest.session !== baseline.session
    || latest.draft !== baseline.draft
    || latest.savedEpoch !== baseline.savedEpoch
}

export function AutomationCenter({ items, loading, listError, onReload, onCreateByChat, renderList, titlebarHost = null }: {
  items: AutomationMeta[]
  loading: boolean
  listError: string
  onReload: () => Promise<void>
  onCreateByChat: () => void
  renderList: (body: ReactNode, actions: { onCreate: () => void; onImport: () => void }) => ReactNode
  titlebarHost?: HTMLDivElement | null
}) {
  const t = useT()
  const lang = useLang()
  const [draftState] = useWindowStore(automationDraftStore)
  const [localError, setLocalError] = useState('')
  const [runningId, setRunningId] = useState<string | null>(null)
  const [canvasEpoch, setCanvasEpoch] = useState(0)
  const savedEpochSeen = useRef(draftState.savedEpoch)
  const editing = draftState.draft
  const hasEditingDraft = Boolean(editing)

  const loadList = useCallback(async () => {
    try {
      await onReload()
      setLocalError('')
    } catch (err) {
      setLocalError(err instanceof Error ? err.message : String(err))
    }
  }, [onReload])

  useEffect(() => {
    if (draftState.savedEpoch === savedEpochSeen.current) return
    savedEpochSeen.current = draftState.savedEpoch
    if (draftState.status === 'saved') void loadList()
  }, [draftState.savedEpoch, draftState.status, loadList])

  useEffect(() => (hasEditingDraft ? attachAutomationDraftView() : undefined), [hasEditingDraft])

  // 离开本页不是取消：未保存的草稿留在窗口里，保存完成后也不会写进另一份自动化。
  useEffect(() => () => {
    void flushAutomationDraft().catch(() => {})
  }, [])

  useEffect(() => {
    if (!isTauriRuntime()) return
    let cancelled = false
    let unlisten: (() => void) | undefined
    void api.onAutomationChanged((event) => {
      if (cancelled) return
      const current = automationDraftStore.getSnapshot()
      if (!current.draft || event.id !== current.draft.id) return
      if (event.kind === 'deleted') {
        forgetAutomationDraft(event.id)
        setHash('#chat/automations')
        return
      }
      if (current.status === 'saving') return
      if (event.updatedAt && event.updatedAt === current.lastSelfUpdatedAt) return
      if (current.dirty) {
        markAutomationConflict(t.chatAutomationRemoteUpdate)
        return
      }
      const baseline = captureDraftReadBaseline()
      void automationApi.get(current.draft.id).then((fresh) => {
        if (cancelled) return
        const latest = automationDraftStore.getSnapshot()
        if (latest.draft?.id !== fresh.id) return
        if (latest.dirty || latest.status === 'saving') {
          markAutomationConflict(t.chatAutomationRemoteUpdate)
          return
        }
        if (draftReadMoved(baseline)) return
        if (
          fresh.updatedAt === latest.lastSelfUpdatedAt
          || fresh.updatedAt === latest.draft.updatedAt
        ) {
          return
        }
        showAutomation(fresh)
        setCanvasEpoch((n) => n + 1)
      }).catch(() => {})
    }).then((fn) => {
      if (cancelled) fn()
      else unlisten = fn
    }).catch(() => {})
    return () => {
      cancelled = true
      unlisten?.()
    }
  }, [t])

  const openId = useCallback(async (id: string) => {
    const request = claimAutomationNavigation()
    const snap = automationDraftStore.getSnapshot()
    if (snap.draft?.id === id && (snap.dirty || snap.status === 'saving')) return
    const session = snap.session
    try {
      await flushAutomationDraft()
      if (!automationNavigationCurrent(request)) return
      const current = automationDraftStore.getSnapshot()
      if (current.session !== session && current.draft) return
      const baseline = captureDraftReadBaseline()
      const automation = await automationApi.get(id)
      if (!automationNavigationCurrent(request)) return
      const latest = automationDraftStore.getSnapshot()
      if (latest.session !== session && latest.draft) return
      if (latest.draft?.id === id) {
        if (latest.dirty || latest.status === 'saving') {
          if (automation.updatedAt !== latest.draft.updatedAt) markAutomationConflict(t.chatAutomationRemoteUpdate)
          return
        }
        if (draftReadMoved(baseline)) return
        if (automation.updatedAt === latest.draft.updatedAt) {
          setHash(automationHash(id))
          return
        }
      }
      const refreshMounted = latest.draft?.id === automation.id
      showAutomation(automation)
      setLocalError('')
      // 同一份文档换内容时 key 必须变，否则节点、连线和视口仍是挂载时的那一份，改名会把旧图写回去。
      setCanvasEpoch((epoch) => (refreshMounted ? epoch + 1 : 0))
      setHash(automationHash(id))
    } catch (err) {
      if (!automationNavigationCurrent(request)) return
      const current = automationDraftStore.getSnapshot()
      if (current.session !== session && current.draft && current.draft.id !== id) return
      if (current.draft) setHash(automationHash(current.draft.id))
      if (!current.error && !current.remoteHint) {
        notifyError(err instanceof Error ? err.message : String(err))
      }
    }
  }, [t])

  const discardAndBack = useCallback(async () => {
    const request = claimAutomationNavigation()
    const snap = automationDraftStore.getSnapshot()
    if (!snap.draft) return
    const phase = deriveDraftLifecyclePhase(snap.status)
    const reason = phase === 'version_conflict'
      ? 'version_conflict'
      : phase === 'save_error'
        ? 'save_error'
        : 'unsaved'
    const confirmed = await confirmDiscardDraftExit({ lang, reason })
    if (!confirmed || !automationNavigationCurrent(request)) return
    if (automationDraftStore.getSnapshot().session !== snap.session) return
    discardAutomationDraft()
    setHash('#chat/automations')
    void loadList()
  }, [lang, loadList])

  const loadLatestFromConflict = useCallback(async () => {
    const snap = automationDraftStore.getSnapshot()
    if (!snap.draft) return
    const labels = draftLifecycleLabels(lang)
    const confirmed = await confirmDialog({
      message: labels.loadLatestConfirm,
      confirmLabel: labels.loadLatest,
      danger: true,
    })
    if (!confirmed) return
    if (automationDraftStore.getSnapshot().session !== snap.session) return
    try {
      const fresh = await automationApi.get(snap.draft.id)
      if (automationDraftStore.getSnapshot().session !== snap.session) return
      showAutomation(fresh)
      setCanvasEpoch((epoch) => epoch + 1)
    } catch (err) {
      notifyError(err instanceof Error ? err.message : String(err))
    }
  }, [lang])

  const overwriteWithDraft = useCallback(() => {
    void flushAutomationDraft({ force: true }).catch(() => {})
  }, [])

  const backToList = useCallback(async () => {
    const request = claimAutomationNavigation()
    const snap = automationDraftStore.getSnapshot()
    const session = snap.session
    const priorPhase = deriveDraftLifecyclePhase(snap.status)
    const wasBlocked = isDraftBlocked(priorPhase)
    try {
      await flushAutomationDraft()
      if (!automationNavigationCurrent(request)) return
      if (automationDraftStore.getSnapshot().session !== session) return
      discardAutomationDraft()
      setHash('#chat/automations')
      void loadList()
    } catch {
      if (!automationNavigationCurrent(request)) return
      const latest = automationDraftStore.getSnapshot()
      if (latest.session !== session) return
      if (wasBlocked) {
        const latestPhase = deriveDraftLifecyclePhase(latest.status)
        const confirmed = await confirmDiscardDraftExit({
          lang,
          reason: latestPhase === 'version_conflict' ? 'version_conflict' : 'save_error',
        })
        if (!automationNavigationCurrent(request)) return
        if (automationDraftStore.getSnapshot().session !== session) return
        if (confirmed) {
          discardAutomationDraft()
          setHash('#chat/automations')
          void loadList()
          return
        }
      }
      const current = automationDraftStore.getSnapshot().draft
      if (current) setHash(automationHash(current.id))
    }
  }, [lang, loadList])

  useEffect(() => {
    const syncFromHash = () => {
      const id = getRouteAutomationId()
      if (id) void openId(id)
      else if (automationDraftStore.getSnapshot().draft) void backToList()
    }
    window.addEventListener('hashchange', syncFromHash)
    const retained = automationDraftStore.getSnapshot().draft
    if (!getRouteAutomationId() && retained) setHash(automationHash(retained.id))
    else syncFromHash()
    return () => {
      claimAutomationNavigation()
      window.removeEventListener('hashchange', syncFromHash)
    }
  }, [openId, backToList])

  const persist = useCallback((next: Automation) => {
    stageAutomationDraft(next)
  }, [])

  const createWithAutomation = useCallback(async (draft: Automation) => {
    const request = claimAutomationNavigation()
    try {
      if (automationDraftStore.getSnapshot().draft) await flushAutomationDraft()
      if (!automationNavigationCurrent(request)) return
      const saved = isTauriRuntime() ? await automationApi.save(draft) : draft
      if (!automationNavigationCurrent(request)) return
      showAutomation(saved)
      setCanvasEpoch(0)
      setHash(automationHash(saved.id))
      void loadList()
    } catch (err) {
      if (!automationNavigationCurrent(request)) return
      notifyError(err instanceof Error ? err.message : String(err))
    }
  }, [loadList])

  const create = useCallback(async () => {
    const blank = createBlankAutomation()
    blank.name = t.chatAutomationUntitled
    await createWithAutomation(blank)
  }, [createWithAutomation, t])

  const importFromFile = useCallback(async () => {
    const request = claimAutomationNavigation()
    if (!isTauriRuntime()) return
    try {
      const picked = await openDialog({
        multiple: false,
        filters: [{ name: 'JSON', extensions: ['json'] }],
      })
      if (typeof picked !== 'string') return
      if (automationDraftStore.getSnapshot().draft) await flushAutomationDraft()
      if (!automationNavigationCurrent(request)) return
      const imported = await automationApi.importFromFile(picked)
      if (!automationNavigationCurrent(request)) return
      showAutomation(imported)
      setCanvasEpoch(0)
      setHash(automationHash(imported.id))
      void loadList()
    } catch (err) {
      if (!automationNavigationCurrent(request)) return
      const message = err instanceof Error ? err.message : String(err)
      notifyError(`${t.chatAutomationImportFailed}${message}`)
    }
  }, [loadList, t])

  if (editing) {
    const saveStatus: AutomationEditorSaveStatus = {
      status: draftState.status,
      error: draftState.error,
      remoteHint: draftState.remoteHint,
      onRetry: () => { void flushAutomationDraft().catch(() => {}) },
      onDiscardAndBack: () => { void discardAndBack() },
      onLoadLatest: () => { void loadLatestFromConflict() },
      onOverwriteDraft: overwriteWithDraft,
    }
    return (
      <div className="flex h-full min-h-0 flex-1 flex-col">
        <Suspense fallback={null}>
          <AutomationEditor
            key={`${editing.id}:${canvasEpoch}`}
            automation={editing}
            onChange={persist}
            onBack={backToList}
            onFlushSave={flushAutomationDraft}
            saveStatus={saveStatus}
            titlebarHost={titlebarHost}
          />
        </Suspense>
      </div>
    )
  }

  return renderList(
    <AutomationList
      items={items}
      loading={loading}
      error={localError || listError}
      runningId={runningId}
      onCreate={() => void create()}
      onCreateTemplate={(draft) => void createWithAutomation(draft)}
      onCreateByChat={onCreateByChat}
      onOpen={(id) => void openId(id)}
      onRunNow={(id) => {
        setRunningId(id)
        void automationApi.run(id)
          .then(() => loadList())
          .catch((err) => {
            notifyError(err instanceof Error ? err.message : String(err))
          })
          .finally(() => setRunningId((prev) => (prev === id ? null : prev)))
      }}
      onToggle={(id, enabled) => {
        void automationApi.setEnabled(id, enabled).then(loadList).catch((err) => {
          notifyError(err instanceof Error ? err.message : String(err))
        })
      }}
      onDelete={async (id) => {
        if (!(await confirmDialog({ message: t.chatAutomationDeleteConfirm, confirmLabel: t.dialogDelete, danger: true }))) return
        try {
          await deleteAutomationDraft(id, () => automationApi.remove(id))
          await loadList()
        } catch (err) {
          notifyError(err instanceof Error ? err.message : String(err))
        }
      }}
    />,
    { onCreate: () => void create(), onImport: () => void importFromFile() },
  )
}
