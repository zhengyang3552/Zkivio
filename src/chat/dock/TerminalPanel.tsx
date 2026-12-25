import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { environmentView, subscribeEnvironmentView, type EnvironmentView } from '../../api/environmentView'
import { notifyError } from '../../components/appNoticeStore'
import { Select } from '../../settings/public/controls'
import { terminalApi, type TerminalAction, type TerminalGroup } from './terminalApi'
import { forgetTerminalPreview, terminalPreviewReader } from './terminalPreview'
import { useDockCapabilities } from './useDockCapabilities'
import { Terminal } from '@xterm/xterm'
import { FitAddon } from '@xterm/addon-fit'
import { WebglAddon } from '@xterm/addon-webgl'
import '@xterm/xterm/css/xterm.css'
import { RotateCw, XCircle } from 'lucide-react'
import { i18n, type Lang } from '../../components/i18n'
import { insertTextIntoComposer } from '../composerInsert'
import { Button, IconButton } from '../../components/Button'
import { isTauriRuntime } from '../utils'

/** mono 栈 + Nerd Font 兜底（starship 等提示符的图标字形，普通 mono 字体没有会变豆腐块）。 */
const TERMINAL_FONT_FAMILY =
  'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Symbols Nerd Font Mono", "NerdFontsSymbols Nerd Font Mono", monospace'

/** 终端是常驻深色面（用户指定 #1e1e2d，对齐其参考终端），不随 App 深浅色翻转；
    文字/ANSI 用深色底调色板。 */
const TERMINAL_BG = '#1e1e2d'

const TERMINAL_THEME = {
  background: TERMINAL_BG,
  foreground: '#d4d4d8',
  cursor: '#e4e4e7',
  cursorAccent: '#18181b',
  selectionBackground: 'rgba(255, 255, 255, 0.22)',
  black: '#3f3f46',
  red: '#f87171',
  green: '#4ade80',
  yellow: '#facc15',
  blue: '#60a5fa',
  magenta: '#c084fc',
  cyan: '#22d3ee',
  white: '#e4e4e7',
  brightBlack: '#71717a',
  brightRed: '#fca5a5',
  brightGreen: '#86efac',
  brightYellow: '#fde047',
  brightBlue: '#93c5fd',
  brightMagenta: '#d8b4fe',
  brightCyan: '#67e8f9',
  brightWhite: '#fafafa',
} satisfies Record<string, string>

type TerminalPanelProps = {
  workdir: string
  conversationId: string | null
  active: boolean
  lang: Lang
  pendingAction?: TerminalAction | null
  onActionStarted?: (id: string) => void
}

export function TerminalPanel(props: TerminalPanelProps) {
  const { workdir, conversationId, lang } = props
  const owner = useSyncExternalStore(subscribeEnvironmentView, environmentView, environmentView)
  const rights = useDockCapabilities(workdir)
  const message = !isTauriRuntime() ? i18n[lang].dockTerminalUnavailable
    : !workdir ? i18n[lang].dockNoWorkdir
    : rights.loading ? '…'
    : !rights.terminal ? (lang === 'zh' ? '此设备未授权在该项目中使用终端。' : 'Terminal access is unavailable for this device and project.')
    : null
  if (message) return <div className="flex flex-1 items-center justify-center p-4 text-center text-[12px] text-neutral-400 dark:text-neutral-500">{message}</div>
  return <TerminalWorkspace key={JSON.stringify([owner.revision, workdir, conversationId])} {...props} owner={owner} />
}

function TerminalWorkspace({
  owner, workdir, conversationId, active, lang, pendingAction, onActionStarted,
}: TerminalPanelProps & { owner: EnvironmentView }) {
  const api = useMemo(() => terminalApi(owner, workdir, conversationId), [owner, workdir, conversationId])
  const [group, setGroup] = useState<TerminalGroup | null>(null)
  const [busy, setBusy] = useState(false)
  const t = i18n[lang]
  const acknowledged = useRef(onActionStarted)
  acknowledged.current = onActionStarted
  const request = useRef(pendingAction)
  request.current = pendingAction
  const started = useRef(false)
  const actionId = pendingAction?.id

  useEffect(() => {
    if (!active || (started.current && !actionId)) return
    const action = request.current
    let disposed = false
    setBusy(true)
    void (async () => {
      try {
        const next = await api.open(action ?? undefined)
        if (!disposed) setGroup(next)
      } catch (error) {
        if (!disposed) notifyError(String(error))
      } finally {
        if (!disposed) {
          started.current = true
          setBusy(false)
          if (action) acknowledged.current?.(action.id)
        }
      }
    })()
    return () => { disposed = true }
  }, [api, active, actionId])

  const id = group?.sessionId
  const sessions = group?.sessions ?? []
  const actionName = sessions.find(s => s.sessionId === id)?.name
  const select = async (sessionId: string) => {
    if (sessionId && group) {
      setGroup({ ...group, sessionId })
      return
    }
    setBusy(true)
    try {
      setGroup(await api.open())
    } catch (error) {
      notifyError(String(error))
    } finally {
      setBusy(false)
    }
  }
  const close = async (restart: boolean) => {
    if (!id) return select('')
    setBusy(true)
    try {
      await api.close(id)
      forgetTerminalPreview(owner, workdir, conversationId, id)
      const remaining = sessions.filter(s => s.sessionId !== id)
      setGroup({ sessions: remaining, sessionId: remaining[0]?.sessionId ?? '' })
      if (restart) setGroup(await api.open())
    } catch (error) {
      notifyError(String(error))
    } finally {
      setBusy(false)
    }
  }
  const options = sessions.map(s => ({ value: s.sessionId, label: s.name ?? t.dockTabTerminal }))
  if (!sessions.some(s => s.name === null)) options.unshift({ value: '', label: t.dockTabTerminal })
  return (
    <>
      <div className="flex shrink-0 items-center gap-0.5 border-b border-neutral-200/70 px-2 py-1">
        {options.length > 1 && (
          <div className="min-w-0 max-w-[50%]">
            <Select size="sm" value={id ?? ''} onChange={select} options={options}
              ariaLabel={t.dockTabTerminal} disabled={busy} />
          </div>
        )}
        <span className="min-w-0 flex-1 truncate font-mono text-[11px] text-neutral-400 dark:text-neutral-500" title={workdir}>
          {workdir}
        </span>
        {!actionName && <IconButton label={t.dockTerminalRestart} size="sm" variant="ghost" disabled={busy} onClick={() => void close(true)}>
          <RotateCw size={12} />
        </IconButton>}
        <IconButton label={t.dockTerminalKill} size="sm" variant="ghost" disabled={busy || !id} onClick={() => void close(false)}>
          <XCircle size={12} />
        </IconButton>
      </div>
      {id && <TerminalScreen key={id} api={api} sessionId={id} actionName={actionName} lang={lang}
        owner={owner} workdir={workdir} conversationId={conversationId} />}
      {!busy && !id && <div className="p-2 text-xs">{t.dockTerminalExited}</div>}
    </>
  )
}

function TerminalScreen({ api, sessionId, lang, owner, workdir, conversationId, actionName }: {
  actionName?: string | null
  owner: EnvironmentView
  workdir: string
  conversationId: string | null
  api: ReturnType<typeof terminalApi>
  sessionId: string
  lang: Lang
}) {
  const containerRef = useRef<HTMLDivElement>(null)
  const [connection, setConnection] = useState<'ready' | 'retry' | 'closed'>('ready')
  const [exit, setExit] = useState<{ code: number; tail: string }>()
  const language = useRef(lang)
  language.current = lang
  useEffect(() => {
    const container = containerRef.current
    if (!container) return
    let disposed = false
    const term = new Terminal({
      fontSize: 12,
      fontFamily: TERMINAL_FONT_FAMILY,
      lineHeight: 1.25,
      cursorBlink: true,
      scrollback: 5000,
      theme: TERMINAL_THEME,
    })
    const fit = new FitAddon()
    term.loadAddon(fit)
    term.open(container)
    try {
      const webgl = new WebglAddon()
      webgl.onContextLoss(() => webgl.dispose())
      term.loadAddon(webgl)
    } catch (error) {
      console.warn('[dock] webgl addon unavailable, fallback to canvas:', error)
    }

    const detectPreview = terminalPreviewReader(owner, workdir, conversationId, sessionId)
    let connected = false
    let lastSize = ''
    const syncResize = () => {
      const dims = fit.proposeDimensions()
      if (!dims || !Number.isFinite(dims.cols) || !Number.isFinite(dims.rows) || dims.cols < 2 || dims.rows < 1) return
      const size = dims.cols + 'x' + dims.rows
      if (lastSize === size) return
      lastSize = size
      fit.fit()
      void api.resize(sessionId, term.cols, term.rows).catch(() => { lastSize = '' })
    }
    const observer = new ResizeObserver(syncResize)
    observer.observe(container)
    syncResize()

    // Keep key order across independent RPCs. Never replay unknown input after a transport failure.
    let pending = Promise.resolve()
    const input = term.onData(data => {
      if (disposed || !connected) return
      pending = pending.then(async () => {
        if (disposed || !connected) return
        await api.write(sessionId, data)
      }).catch(error => {
        connected = false
        if (!disposed) notifyError(String(error))
      })
    })

    void (async () => {
      let cursor = 0
      let delay = 250
      while (!disposed) {
        try {
          const page = await api.read(sessionId, cursor)
          if (disposed) return
          if (!connected) {
            setConnection('ready')
            syncResize()
          }
          connected = true
          delay = 250
          if (page.truncated) term.reset()
          if (page.data) {
            const bytes = Uint8Array.from(atob(page.data), c => c.charCodeAt(0))
            detectPreview(bytes, page.truncated)
            await new Promise<void>(resolve => term.write(bytes, resolve))
          }
          cursor = page.cursor
          if (page.code !== null) {
            forgetTerminalPreview(owner, workdir, conversationId, sessionId)
            connected = false
            if (disposed) return
            if (actionName) {
              // Read rendered text, without escape sequences or an unbounded log in the draft.
              const buffer = term.buffer.active
              const lines: string[] = []
              for (let i = buffer.length - 1; i >= 0 && lines.length < 40; i--) {
                const text = buffer.getLine(i)?.translateToString(true) ?? ''
                if (text || lines.length) lines.push(text)
              }
              setExit({ code: page.code, tail: lines.reverse().join('\n').slice(-4000) })
            }
            term.writeln('\r\n[' + i18n[language.current].dockTerminalExited + ' (code ' + page.code + ')]')
            return
          }
        } catch (error) {
          if (disposed) return
          connected = false
          if (/terminal session (not found|closed)/i.test(String(error))) {
            forgetTerminalPreview(owner, workdir, conversationId, sessionId)
            setConnection('closed')
            return
          }
          setConnection('retry')
          await new Promise(resolve => setTimeout(resolve, delay))
          delay = Math.min(5000, delay * 2)
        }
      }
    })()

    return () => {
      disposed = true
      observer.disconnect()
      input.dispose()
      term.dispose()
    }
  }, [api, sessionId, owner, workdir, conversationId, actionName])

  return <>
    {connection !== 'ready' && <div className="min-w-0 truncate whitespace-nowrap px-2 text-xs" role="status">
      {connection === 'closed' ? i18n[lang].dockTerminalExited : lang === 'zh' ? '正在重新连接终端…' : 'Reconnecting to terminal…'}
    </div>}
    {exit && actionName && <div className="flex items-center gap-2 px-2 py-1 text-xs">
      <span className="min-w-0 flex-1 truncate">{actionName} · {lang === 'zh' ? '退出码' : 'Exit code'} {exit.code}</span>
      <Button size="sm" variant="ghost" title={exit.tail}
        onClick={() => insertTextIntoComposer([workdir, actionName + ' · exit ' + exit.code, exit.tail].join('\n'))}>
        {lang === 'zh' ? '引用结果' : 'Quote result'}
      </Button>
    </div>}
    <div ref={containerRef} className="min-h-0 flex-1 px-2 py-1 [&_.xterm]:h-full" />
  </>
}
