import { insertTextIntoComposer } from '../composerInsert'
import { Input } from '../../settings/public/controls'
import { isEmbeddedDock, useDockCapabilities } from './useDockCapabilities'
import { useCallback, useEffect, useRef, useState } from 'react'
import { ExternalLink, RefreshCw, X } from 'lucide-react'
import { ErrorNotice } from '../../components/AppNotice'
import { Button, IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import { i18n, type I18n, type Lang } from '../../components/i18n'
import { useTauriEvent } from '../hooks/useTauriEvent'
import { previewApi, type PreviewFrame } from './previewApi'

export function PreviewPanel({ conversationId, lang, workdir = '', previewUrl }: {
  conversationId: string | null; lang: Lang; workdir?: string; previewUrl?: string
}) {
  const t = i18n[lang]
  if (!conversationId) return <p className="p-4 text-xs text-muted-foreground">{t.dockPreviewEmpty}</p>
  const local = isEmbeddedDock()
  return <>
    {workdir && <ProjectPreview key={JSON.stringify([conversationId, workdir])}
      conversationId={conversationId} workdir={workdir} initialUrl={previewUrl} lang={lang} />}
    {local && <PreviewSessions key={conversationId} conversationId={conversationId} t={t} />}
  </>
}

function ProjectPreview({ conversationId, workdir, initialUrl, lang }: {
  conversationId: string; workdir: string; initialUrl?: string; lang: Lang
}) {
  const zh = lang === 'zh'
  const [typedUrl, setUrl] = useState<string>()
  const url = typedUrl ?? initialUrl ?? ''
  const [frame, setFrame] = useState<Awaited<ReturnType<typeof previewApi.capture>>>()
  const [pending, setPending] = useState(false)
  const { terminal, loading } = useDockCapabilities(workdir)
  const label = zh ? '开发服务器地址' : 'Development server address'
  const capture = async () => {
    if (pending || !url.trim() || !terminal) return
    setUrl(url)
    setPending(true)
    setFrame(undefined)
    try {
      setFrame(await previewApi.capture(workdir, conversationId, url.trim()))
    } catch (err) {
      if (!(err instanceof DOMException && err.name === 'AbortError')) notifyError(String(err))
    } finally {
      setPending(false)
    }
  }
  return (
    <section className="custom-scrollbar min-h-0 overflow-y-auto border-b border-border p-3" aria-label={label}>
      <form className="flex items-center gap-1" onSubmit={event => { event.preventDefault(); void capture() }}>
        <div className="min-w-0 flex-1"><Input aria-label={label} value={url} disabled={pending} placeholder="http://localhost:3000"
          onChange={next => { setFrame(undefined); setUrl(next) }} /></div>
        <Button size="sm" type="submit" disabled={!terminal || pending || !url.trim()}>
          {pending ? i18n[lang].dockPreviewLoading : zh ? '采集预览' : 'Capture'}
        </Button>
      </form>
      <p className="mt-1 text-xs text-muted-foreground">{!loading && !terminal ? i18n[lang].dockDevelopmentReadOnly
        : zh ? '在项目所在设备上打开本地地址。选择元素可带回对话。' : 'Captured on the project host. Pick an element to add it to chat.'}</p>
      {frame && <>
        <img className="mt-2 w-full rounded-md" src={frame.src} alt={i18n[lang].dockPreviewScreen} />
        {frame.truncated && <p className="text-xs text-muted-foreground">{zh ? '长页面仅显示上半部分' : 'Long page clipped'}</p>}
        <div className="mt-2 flex flex-wrap gap-1">
          {frame.elements.map(({ role, name }, index) => <Button key={index} variant="ghost" size="sm"
            title={role + ' · ' + name} onClick={() => insertTextIntoComposer([url.trim(), role, name].join(' · '))}>
            <span className="max-w-48 truncate">{role} · {name}</span>
          </Button>)}
        </div>
      </>}
    </section>
  )
}

function PreviewSessions({ conversationId, t }: { conversationId: string; t: I18n }) {
  const [ids, setIds] = useState<string[] | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [preferred, setPreferred] = useState<string | null>(null)
  const revision = useRef(0)
  const refresh = useCallback(async () => {
    const request = ++revision.current
    try {
      const next = await previewApi.list(conversationId)
      if (request !== revision.current) return
      setIds(next)
      setError(null)
    } catch (cause) {
      if (request === revision.current) setError(String(cause))
    }
  }, [conversationId])

  useTauriEvent(previewApi.subscribe, (event) => {
    if (event.conversationId !== conversationId || event.kind === 'updated') return
    if (event.kind === 'opened') setPreferred(event.id)
    void refresh()
  }, [conversationId, refresh])

  useEffect(() => {
    void refresh()
    return () => { revision.current += 1 }
  }, [refresh])

  const selected = preferred && ids?.includes(preferred) ? preferred : ids?.[0]
  return (
    <section className="custom-scrollbar min-h-0 flex-1 overflow-y-auto p-3" aria-label={t.dockTabPreview}>
      <ErrorNotice message={error} />
      {error && <Button size="sm" variant="ghost" onClick={() => void refresh()}>{t.dockPreviewRetry}</Button>}
      {!error && !ids && <p className="text-xs text-neutral-500" role="status">{t.dockPreviewLoading}</p>}
      {!error && ids?.length === 0 && <p className="text-xs text-neutral-500">{t.dockPreviewEmpty}</p>}
      {ids && ids.length > 1 && (
        <div className="mb-2 flex flex-wrap gap-1" role="group" aria-label={t.dockTabPreview}>
          {[...ids].reverse().map((id, index) => (
            <Button key={id} size="sm" variant={selected === id ? 'default' : 'ghost'}
              aria-pressed={selected === id} onClick={() => setPreferred(id)}>
              {t.dockPreviewNamed.replace('{number}', String(index + 1))}
            </Button>
          ))}
        </div>
      )}
      {selected && <PreviewScreen key={selected} conversationId={conversationId} id={selected} t={t} onClose={refresh} />}
    </section>
  )
}

function PreviewScreen({ conversationId, id, t, onClose }: {
  conversationId: string; id: string; t: I18n; onClose: () => Promise<void>
}) {
  const [frame, setFrame] = useState<PreviewFrame | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [sequence, setSequence] = useState(0)
  const [capturing, setCapturing] = useState(true)
  const [pending, setPending] = useState(false)
  const mounted = useRef(false)
  const refresh = () => setSequence(current => current + 1)

  useTauriEvent(previewApi.subscribe, (event) => {
    if (event.conversationId === conversationId && event.id === id && event.kind === 'updated') refresh()
  }, [conversationId, id])

  useEffect(() => {
    mounted.current = true
    return () => { mounted.current = false }
  }, [])

  useEffect(() => {
    let current = true
    setCapturing(true)
    const timer = window.setTimeout(() => {
      void previewApi.frame(conversationId, id).then(next => {
        if (!current) return
        setFrame(next)
        setError(null)
      }, (cause: unknown) => {
        if (current) setError(String(cause))
      }).finally(() => { if (current) setCapturing(false) })
    }, 100)
    return () => { current = false; window.clearTimeout(timer) }
  }, [conversationId, id, sequence])

  const control = async (kind: 'focus' | 'close') => {
    setPending(true)
    try {
      await previewApi[kind](conversationId, id)
      if (mounted.current && kind === 'close') await onClose()
    } catch (cause) {
      if (mounted.current) notifyError(String(cause))
    } finally {
      if (mounted.current) setPending(false)
    }
  }

  return (
    <div className="overflow-hidden rounded-lg border border-neutral-500/20">
      <div className="flex items-center gap-1 p-2">
        <div className="min-w-0 flex-1 px-1">
          <p className="truncate text-sm text-foreground" title={frame?.title}>{frame?.title || t.dockTabPreview}</p>
          {frame?.url && <p className="truncate text-xs text-neutral-500" title={frame.url}>{frame.url}</p>}
        </div>
        <IconButton label={t.dockPreviewRefresh} size="sm" variant="ghost" disabled={capturing || pending} onClick={refresh}>
          <RefreshCw size={14} aria-hidden="true" />
        </IconButton>
        <IconButton label={t.dockPreviewShowBrowser} size="sm" variant="ghost" disabled={pending} onClick={() => void control('focus')}>
          <ExternalLink size={14} aria-hidden="true" />
        </IconButton>
        <IconButton label={t.dockPreviewClose} size="sm" variant="ghost" disabled={pending} onClick={() => void control('close')}>
          <X size={14} aria-hidden="true" />
        </IconButton>
      </div>
      <ErrorNotice message={error} />
      {frame ? (
        <img className="block h-auto w-full border-t border-neutral-500/20" alt={t.dockPreviewScreen} src={frame.imageSrc} />
      ) : capturing && <p className="p-2 text-xs text-neutral-500" role="status">{t.dockPreviewLoading}</p>}
    </div>
  )
}
