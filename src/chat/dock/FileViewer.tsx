import { isEmbeddedDock, useDockCapabilities } from './useDockCapabilities'
// 文件查看器：文件树点击文件后就地预览（行号 + 轻量语法高亮，@tanstack/react-virtual 虚拟化），
// 可切换编辑（纯文本 textarea）保存。读取/保存走 dock_fs_read / dock_fs_write。
import { memo, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { environmentView, subscribeEnvironmentView, type EnvironmentView } from '../../api/environmentView'
import { ExternalLink, Loader2, Pencil, X } from 'lucide-react'
import { i18n, type Lang } from '../../components/i18n'
import { Button, IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import { highlightCode } from '../ChatMarkdown'
import { dockApi } from './api'
import { basenameOf } from './fileTreeModel'
import { FixedVirtualList, type FixedVirtualListHandle } from './FixedVirtualList'

const CODE_LINE_HEIGHT = 20

/** 扩展名直接当语言 id 用：highlightCode 的规则表本来就按 ts/js/py/rs/css… 分支，
 *  未知扩展名落到通用规则（注释/字符串/数字），不会出错。 */
function languageForFile(name: string): string {
  const lower = name.toLowerCase()
  return lower.includes('.') ? lower.slice(lower.lastIndexOf('.') + 1) : ''
}

/** 单行渲染：只有可见行会真正执行高亮（virtua 惰性渲染子组件）。
 *  ponytail: 逐行独立高亮，跨行块注释会降级成普通文本；查看器够用。 */
const CodeLine = memo(function CodeLine({
  line,
  language,
  lineNo,
  gutterCh,
}: {
  line: string
  language: string
  lineNo: number
  gutterCh: number
}) {
  return (
    <div className="flex font-mono text-[12px] leading-5">
      <span
        className="shrink-0 select-none pr-3 text-right tabular-nums text-neutral-300 dark:text-neutral-600"
        style={{ width: `${gutterCh + 2}ch` }}
      >
        {lineNo}
      </span>
      <span className="select-text whitespace-pre pr-4 text-neutral-800">
        {line ? highlightCode(line, language) : ' '}
      </span>
    </div>
  )
})

type FileViewerProps = {
  workdir: string
  path: string
  line?: number
  requestNonce?: number
  readOnly?: boolean
  lang: Lang
  onClose: () => void
}

// Keep unsaved text in this window only. Never put source files in localStorage.
type FileDraft = { base: string; text: string }
const MAX_DRAFTS = 32
const drafts = new Map<string, FileDraft>()
const savingFiles = new Map<string, Promise<unknown>>()

function readDraft(key: string): FileDraft | undefined {
  const entry = drafts.get(key)
  if (!entry) return undefined
  drafts.delete(key)
  drafts.set(key, entry)
  return entry
}

function writeDraft(key: string, entry: FileDraft): void {
  if (drafts.has(key)) drafts.delete(key)
  drafts.set(key, entry)
  while (drafts.size > MAX_DRAFTS) {
    const oldest = drafts.keys().next().value
    if (oldest === undefined) break
    drafts.delete(oldest)
  }
}

/** @internal Clear module-level file drafts in unit tests. */
// eslint-disable-next-line react-refresh/only-export-components -- test-only helper
export function clearFileViewerDraftsForTest(): void {
  drafts.clear()
}

export function FileViewer(props: FileViewerProps) {
  const owner = useSyncExternalStore(subscribeEnvironmentView, environmentView, environmentView)
  const fileKey = JSON.stringify([owner.environmentId, props.workdir, props.path])
  return <OwnedFileViewer key={JSON.stringify([owner.revision, fileKey, props.readOnly])}
    {...props} fileKey={fileKey} owner={owner} />
}

function OwnedFileViewer({ workdir, path, line, requestNonce, readOnly, lang, onClose, fileKey, owner }:
  FileViewerProps & { fileKey: string; owner: EnvironmentView }) {
  const t = i18n[lang]
  const { fileWrite } = useDockCapabilities(workdir)
  const [content, setContent] = useState<string | null>(null)
  const [error, setError] = useState('')
  const [mode, setMode] = useState<'view' | 'edit'>('view')
  const [draft, setDraft] = useState('')
  const [saving, setSaving] = useState(false)
  const [saveError, setSaveError] = useState('')
  const list = useRef<FixedVirtualListHandle>(null)

  const [conflict, setConflict] = useState(false)
  useEffect(() => {
    let cancelled = false
    void (async () => {
      // A quick return to the same file may race its previous save.
      await savingFiles.get(fileKey)?.catch(() => {})
      if (cancelled || environmentView() !== owner) return
      try {
        const result = await dockApi.fsRead(workdir, path)
        if (cancelled || environmentView() !== owner) return
        setContent(result.content)
        const unsaved = readDraft(fileKey)
        if (readOnly || !unsaved) return
        if (unsaved.text === result.content) {
          drafts.delete(fileKey)
          return
        }
        setDraft(unsaved.text)
        setConflict(unsaved.base !== result.content)
        setMode('edit')
      } catch (err) {
        if (!cancelled) setError(err instanceof Error ? err.message : String(err))
      }
    })()
    return () => { cancelled = true }
  }, [fileKey, owner, path, readOnly, workdir])

  // Escape 关闭（编辑态交给 textarea 自己，避免误丢草稿）。
  useEffect(() => {
    if (mode !== 'view') return
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') onClose()
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [mode, onClose])

  const save = async () => {
    if (!fileWrite || readOnly || conflict || savingFiles.has(fileKey) || environmentView() !== owner) return
    setSaving(true)
    setSaveError('')
    try {
      const request = dockApi.fsWrite(workdir, path, draft)
      savingFiles.set(fileKey, request)
      await request
      if (readDraft(fileKey)?.text === draft) drafts.delete(fileKey)
      setContent(draft)
      setMode('view')
    } catch (err) {
      setSaveError(err instanceof Error ? err.message : String(err))
    } finally {
      savingFiles.delete(fileKey)
      setSaving(false)
    }
  }

  const language = languageForFile(path)
  const lines = useMemo(() => (content !== null ? content.split('\n') : []), [content])
  const gutterCh = String(Math.max(lines.length, 1)).length
  useEffect(() => {
    if (line && lines.length) list.current?.scrollToIndex(Math.min(line, lines.length) - 1, { align: 'center' })
  }, [line, lines.length, requestNonce])

  return (
    <div className="absolute inset-0 z-10 flex flex-col bg-[var(--theme-surface-soft)]">
      {/* 头部：文件名 + 路径 + 操作 */}
      <div className="flex shrink-0 items-center gap-1.5 border-b border-neutral-200/70 px-2 py-1.5">
        <span className="shrink-0 text-[12px] font-medium text-neutral-800">
          {basenameOf(path)}
        </span>
        {path !== basenameOf(path) ? (
          <span className="min-w-0 flex-1 truncate font-mono text-[11px] text-neutral-400 dark:text-neutral-500">
            {path}
          </span>
        ) : (
          <span className="min-w-0 flex-1" />
        )}
        {mode === 'view' && content !== null && fileWrite && !readOnly && (
          <IconButton label={t.dockViewerEdit} size="sm" variant="ghost" onClick={() => { setDraft(content); setMode('edit') }}>
            <Pencil size={13} />
          </IconButton>
        )}
        {isEmbeddedDock() && <IconButton
          label={t.dockOpen}
          size="sm"
          variant="ghost"
          onClick={() => void dockApi.fsOpenPath(workdir, path, 'open').catch((err) => {
            notifyError(err instanceof Error ? err.message : String(err))
          })}
        >
          <ExternalLink size={13} />
        </IconButton>}
        <IconButton label={t.dockViewerClose} size="sm" variant="ghost" onClick={onClose}>
          <X size={13} />
        </IconButton>
      </div>

      {/* 正文 */}
      {error ? (
        <div className="flex flex-1 items-center justify-center px-4 text-center text-[12px] text-neutral-400">
          {error}
        </div>
      ) : content === null ? (
        <div className="flex flex-1 items-center justify-center gap-2 text-[12px] text-neutral-400">
          <Loader2 size={13} className="animate-spin" />
          {t.dockLoading}
        </div>
      ) : mode === 'edit' ? (
        <div className="flex min-h-0 flex-1 flex-col">
          <textarea
            autoFocus
            value={draft}
            readOnly={saving || !fileWrite || conflict}
            onChange={(e) => {
              const text = e.target.value
              if (text === content) drafts.delete(fileKey)
              else writeDraft(fileKey, { base: content, text })
              setDraft(text)
            }}
            spellCheck={false}
            className="custom-scrollbar min-h-0 flex-1 resize-none bg-transparent px-3 py-2 font-mono text-[12px] leading-5 text-neutral-800 outline-none"
          />
          <div className="flex shrink-0 items-center gap-1.5 border-t border-neutral-200/70 px-2 py-1.5">
            {conflict && <span className="min-w-0 flex-1 text-xs" role="status">
              {lang === 'zh' ? '原文件已更改，请复制草稿后取消编辑以查看新版。' : 'File changed. Copy the draft, then cancel to view the latest file.'}
            </span>}
            {saveError && (
              <span className="min-w-0 flex-1 truncate text-[11px] text-danger" title={saveError}>
                {saveError}
              </span>
            )}
            <Button size="sm" variant="ghost" className="ml-auto" disabled={saving} onClick={() => {
              drafts.delete(fileKey)
              setConflict(false)
              setSaveError('')
              setMode('view')
            }}>
              {t.dockViewerCancel}
            </Button>
            <Button size="sm" variant="primary" disabled={saving || !fileWrite || readOnly || conflict} onClick={() => void save()}>
              {saving ? <Loader2 size={13} className="animate-spin" /> : t.dockViewerSave}
            </Button>
          </div>
        </div>
      ) : (
        <FixedVirtualList
          ref={list}
          count={lines.length}
          rowHeight={CODE_LINE_HEIGHT}
          horizontalScroll
          className="custom-scrollbar min-h-0 flex-1 py-1"
          renderRow={(index) => (
            <CodeLine line={lines[index]} language={language} lineNo={index + 1} gutterCh={gutterCh} />
          )}
        />
      )}
    </div>
  )
}
