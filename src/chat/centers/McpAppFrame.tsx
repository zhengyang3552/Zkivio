import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode, type Ref } from 'react'
import { Maximize2, RotateCw, X } from 'lucide-react'
import { api } from '../../api/tauri'
import { IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import { useT } from '../../components/i18n'
import { useThemeKey } from '../chatTheme'
import { htmlThemeCss, readHtmlThemePalette, themedFrameUrl } from '../markdown/htmlPreviewTheme'

const KIVIO_PREVIEW_KEY = 'kivioHtmlPreview'
const MCP_APP_PROTOCOL_VERSION = '2026-01-26'
const FALLBACK_HOST_VERSION = '0.0.0'
const MAX_MESSAGE_CHARS = 4000
const clampHeight = (height: number) => Math.min(2000, Math.max(80, Math.ceil(height)))

type FrameBridgeState = {
  loadCount: number
  initialized: boolean
  disconnected: boolean
}

const createBridgeState = (): FrameBridgeState => ({
  loadCount: 0,
  initialized: false,
  disconnected: false,
})

let cachedHostVersion: string | null = null
let hostVersionRequest: Promise<string> | null = null

function resolveHostVersion(): Promise<string> {
  if (cachedHostVersion) return Promise.resolve(cachedHostVersion)
  if (hostVersionRequest) return hostVersionRequest
  if (typeof api.getAppVersion !== 'function') {
    return Promise.resolve(FALLBACK_HOST_VERSION)
  }
  hostVersionRequest = api.getAppVersion()
    .then((version) => {
      const trimmed = typeof version === 'string' ? version.trim() : ''
      if (trimmed) {
        cachedHostVersion = trimmed
        return trimmed
      }
      hostVersionRequest = null
      return FALLBACK_HOST_VERSION
    })
    .catch(() => {
      hostVersionRequest = null
      return FALLBACK_HOST_VERSION
    })
  return hostVersionRequest
}

/** @internal Reset module-level version cache for isolated unit tests. */
// eslint-disable-next-line react-refresh/only-export-components -- test-only helper
export function resetMcpAppHostVersionCacheForTest(): void {
  cachedHostVersion = null
  hostVersionRequest = null
}

export interface McpAppReference {
  serverId: string
  toolName: string
  resourceUri: string
  title: string
  toolResult: unknown
}

interface JsonRpcMessage {
  jsonrpc?: unknown
  id?: string | number | null
  method?: unknown
  params?: Record<string, unknown>
}

function parseToolInputArguments(raw: unknown): Record<string, unknown> {
  if (raw && typeof raw === 'object' && !Array.isArray(raw)) {
    return raw as Record<string, unknown>
  }
  if (typeof raw === 'string' && raw.trim()) {
    try {
      const parsed = JSON.parse(raw)
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
        return parsed as Record<string, unknown>
      }
    } catch {
      return {}
    }
  }
  return {}
}

function extractUiMessageText(params: Record<string, unknown> | undefined): string {
  if (!params) return ''
  const content = params.content
  if (typeof content === 'string') return content.trim()
  if (Array.isArray(content)) {
    return content
      .flatMap((block) => {
        if (!block || typeof block !== 'object') return []
        const record = block as Record<string, unknown>
        if (record.type === 'text' && typeof record.text === 'string') {
          return [record.text]
        }
        return []
      })
      .join('\n')
      .trim()
  }
  return ''
}

function buildHostContext(displayMode: 'inline' | 'fullscreen', toolName: string, toolCallId?: string) {
  const palette = readHtmlThemePalette()
  return {
    theme: palette.dark ? 'dark' : 'light',
    displayMode,
    availableDisplayModes: ['inline', 'fullscreen'],
    locale: typeof navigator !== 'undefined' ? navigator.language || 'en-US' : 'en-US',
    styles: {
      variables: palette.variables,
    },
    containerDimensions: {
      maxHeight: 2000,
    },
    toolInfo: {
      ...(toolCallId ? { id: toolCallId } : {}),
      tool: { name: toolName },
    },
  }
}

function postJsonRpcResult(target: Window | null | undefined, id: string | number, result: unknown) {
  target?.postMessage({ jsonrpc: '2.0', id, result }, '*')
}

function postJsonRpcError(target: Window | null | undefined, id: string | number, code: number, message: string) {
  target?.postMessage({ jsonrpc: '2.0', id, error: { code, message } }, '*')
}

function postJsonRpcNotification(target: Window | null | undefined, method: string, params: Record<string, unknown>) {
  target?.postMessage({ jsonrpc: '2.0', method, params }, '*')
}

export function McpAppFrame({
  reference,
  conversationId,
  toolCallId,
  originToolCallId,
  toolArguments,
  onSendPrompt,
  fallback = null,
}: {
  reference: McpAppReference
  conversationId: string
  toolCallId?: string
  originToolCallId: string
  toolArguments?: unknown
  onSendPrompt?: (prompt: string) => void
  fallback?: ReactNode
}) {
  const t = useT()
  const theme = useThemeKey()
  const [reloadNonce, setReloadNonce] = useState(0)
  const [previewUrl, setPreviewUrl] = useState<string | null>(null)
  const [prefersBorder, setPrefersBorder] = useState(false)
  const [loading, setLoading] = useState(true)
  const [failed, setFailed] = useState(false)
  const [fullscreen, setFullscreen] = useState(false)
  const [height, setHeight] = useState(160)
  const [measured, setMeasured] = useState(false)
  const frameRef = useRef<HTMLIFrameElement>(null)
  const dialogFrameRef = useRef<HTMLIFrameElement>(null)
  const dialogRef = useRef<HTMLDialogElement>(null)

  const activeInlineWindowRef = useRef<Window | null>(null)
  const inlineBridgeRef = useRef<FrameBridgeState>(createBridgeState())
  const dialogBridgeRef = useRef<FrameBridgeState>(createBridgeState())
  const hostVersionRef = useRef(cachedHostVersion ?? FALLBACK_HOST_VERSION)
  /** Once an MCP App reports its own height via SEP-1865 size-changed, ignore fallback bootstrap height pings to prevent feedback loops. */
  const appManagesSizeRef = useRef(false)

  useEffect(() => {
    let active = true
    if (cachedHostVersion) {
      hostVersionRef.current = cachedHostVersion
      return
    }
    void resolveHostVersion().then((version) => {
      if (active) hostVersionRef.current = version
    })
    return () => { active = false }
  }, [])

  const parsedArguments = useMemo(() => parseToolInputArguments(toolArguments), [toolArguments])
  const origin = useMemo(() => ({
    conversationId,
    serverId: reference.serverId,
    resourceUri: reference.resourceUri,
    originToolCallId,
  }), [conversationId, reference.serverId, reference.resourceUri, originToolCallId])
  const inlineSrc = useMemo(() => (previewUrl ? themedFrameUrl(previewUrl) : null), [previewUrl])
  const fullscreenSrc = useMemo(() => (fullscreen && previewUrl ? themedFrameUrl(previewUrl) : null), [fullscreen, previewUrl])

  useEffect(() => {
    let active = true
    let previewId: string | null = null
    setLoading(true)
    setFailed(false)
    setPreviewUrl(null)
    setMeasured(false)
    appManagesSizeRef.current = false
    inlineBridgeRef.current = createBridgeState()
    dialogBridgeRef.current = createBridgeState()
    void api.loadMcpAppResource(origin)
      .then((loaded) => {
        previewId = loaded.previewId
        if (!active) {
          void api.releaseHtmlPreview(loaded.previewId).catch(() => {})
          return
        }
        setPreviewUrl(loaded.url)
        setPrefersBorder(loaded.prefersBorder)
        setLoading(false)
      })
      .catch(() => {
        if (active) {
          setLoading(false)
          setFailed(true)
        }
      })
    return () => {
      active = false
      const inline = activeInlineWindowRef.current
      if (inline) postJsonRpcNotification(inline, 'ui/resource-teardown', {})
      activeInlineWindowRef.current = null
      if (previewId) void api.releaseHtmlPreview(previewId).catch(() => {})
    }
  }, [origin, reloadNonce])

  const syncThemeAndContext = useCallback((target: Window | null | undefined, displayMode: 'inline' | 'fullscreen') => {
    if (!target) return
    target.postMessage({ [KIVIO_PREVIEW_KEY]: 'theme', value: htmlThemeCss() }, '*')
    postJsonRpcNotification(
      target,
      'ui/notifications/host-context-changed',
      buildHostContext(displayMode, reference.toolName, toolCallId),
    )
  }, [reference.toolName, toolCallId])

  useEffect(() => {
    // inline 实例始终是 inline（全屏由 dialog 里的独立实例承担），否则切全屏后 inline 会误报 fullscreen。
    if (!inlineBridgeRef.current.disconnected) {
      syncThemeAndContext(frameRef.current?.contentWindow, 'inline')
    }
    if (fullscreen && !dialogBridgeRef.current.disconnected) {
      syncThemeAndContext(dialogFrameRef.current?.contentWindow, 'fullscreen')
    }
  }, [theme, fullscreen, syncThemeAndContext])

  useEffect(() => {
    const dialog = dialogRef.current
    if (fullscreen && previewUrl && !failed && dialog && !dialog.open) {
      dialog.showModal()
    }
  }, [fullscreen, previewUrl, failed])

  const openFullscreen = useCallback(() => {
    dialogBridgeRef.current = createBridgeState()
    setFullscreen(true)
  }, [])

  const closeFullscreen = useCallback(() => {
    const dialogWindow = dialogFrameRef.current?.contentWindow
    if (dialogWindow && !dialogBridgeRef.current.disconnected) {
      postJsonRpcNotification(dialogWindow, 'ui/resource-teardown', {})
    }
    dialogBridgeRef.current = createBridgeState()
    setFullscreen(false)
  }, [])

  useEffect(() => {
    if (!previewUrl) return
    let active = true
    const onMessage = (event: MessageEvent) => {
      const data = event.data as (JsonRpcMessage & Record<string, unknown>) | null
      if (!data || typeof data !== 'object') return
      const inline = frameRef.current?.contentWindow
      const dialog = dialogFrameRef.current?.contentWindow
      const fromInline = !!inline && event.source === inline
      const fromDialog = fullscreen && !!dialog && event.source === dialog
      if (!fromInline && !fromDialog) return
      const target = fromInline ? inline : dialog
      const bridge = fromInline ? inlineBridgeRef.current : dialogBridgeRef.current
      if (bridge.disconnected) return

      // Support Kivio's built-in preview messages so simple HTML apps work even without the ext-apps SDK.
      if (typeof data[KIVIO_PREVIEW_KEY] === 'string') {
        const kind = data[KIVIO_PREVIEW_KEY]
        if (fromInline && kind === 'height' && !appManagesSizeRef.current && typeof data.value === 'number' && Number.isFinite(data.value)) {
          setHeight(clampHeight(data.value))
          setMeasured(true)
        } else if (kind === 'error') {
          if (fromDialog) closeFullscreen()
          setFailed(true)
        } else if (kind === 'open' && typeof data.value === 'string'
          && /^https?:\/\//i.test(data.value) && navigator.userActivation?.isActive) {
          void api.openExternal(data.value).catch((error) => notifyError(`${t.chatMsgOpenLinkFailed}${String(error)}`))
        } else if (kind === 'prompt' && typeof data.value === 'string'
          && onSendPrompt && navigator.userActivation?.isActive) {
          const prompt = data.value.trim()
          if (prompt && prompt.length <= MAX_MESSAGE_CHARS) onSendPrompt(prompt)
        }
        return
      }

      if (data.jsonrpc !== '2.0' || typeof data.method !== 'string') return
      const method = data.method
      const params = data.params && typeof data.params === 'object' ? data.params : undefined
      const requestId = typeof data.id === 'string' || typeof data.id === 'number' ? data.id : null

      if (requestId === null) {
        if (method === 'ui/notifications/initialized') {
          postJsonRpcNotification(target, 'ui/notifications/tool-input', { arguments: parsedArguments })
          if (reference.toolResult && typeof reference.toolResult === 'object') {
            postJsonRpcNotification(target, 'ui/notifications/tool-result', reference.toolResult as Record<string, unknown>)
          }
        } else if (method === 'ui/notifications/size-changed' && fromInline) {
          const nextHeight = params?.height
          if (typeof nextHeight === 'number' && Number.isFinite(nextHeight)) {
            appManagesSizeRef.current = true
            setHeight(clampHeight(nextHeight))
            setMeasured(true)
          }
        }
        return
      }

      if (method === 'ui/initialize') {
        if (bridge.initialized) {
          bridge.disconnected = true
          if (fromInline) activeInlineWindowRef.current = null
          postJsonRpcError(target, requestId, -32600, 'Duplicate ui/initialize handshake rejected')
          return
        }
        bridge.initialized = true
        postJsonRpcResult(target, requestId, {
          protocolVersion: MCP_APP_PROTOCOL_VERSION,
          hostInfo: { name: 'Kivio', version: hostVersionRef.current },
          hostCapabilities: {
            openLinks: {},
            serverTools: {},
            message: {},
            displayModes: ['inline', 'fullscreen'],
          },
          hostContext: buildHostContext(fromDialog ? 'fullscreen' : 'inline', reference.toolName, toolCallId),
        })
        return
      }

      if (method === 'ping') {
        postJsonRpcResult(target, requestId, {})
        return
      }

      if (method === 'tools/call') {
        const toolName = typeof params?.name === 'string' ? params.name.trim() : ''
        const args = params?.arguments && typeof params.arguments === 'object' && !Array.isArray(params.arguments)
          ? params.arguments as Record<string, unknown>
          : {}
        if (!toolName) {
          postJsonRpcError(target, requestId, -32602, 'Invalid params: missing tool name')
          return
        }
        const canReply = () => active && !bridge.disconnected && (
          target === frameRef.current?.contentWindow || target === dialogFrameRef.current?.contentWindow
        )
        void api.callMcpAppTool({
          origin,
          toolName,
          arguments: args,
        })
          .then((result) => { if (canReply()) postJsonRpcResult(target, requestId, result) })
          .catch((error) => { if (canReply()) postJsonRpcError(target, requestId, -32000, String(error)) })
        return
      }

      if (method === 'ui/message') {
        const text = extractUiMessageText(params)
        if (!onSendPrompt || !text || text.length > MAX_MESSAGE_CHARS || !navigator.userActivation?.isActive) {
          postJsonRpcResult(target, requestId, { isError: true })
          return
        }
        onSendPrompt(text)
        postJsonRpcResult(target, requestId, { isError: false })
        return
      }

      if (method === 'ui/open-link') {
        const url = typeof params?.url === 'string' ? params.url.trim() : ''
        if (!/^https?:\/\//i.test(url) || !navigator.userActivation?.isActive) {
          postJsonRpcResult(target, requestId, { isError: true })
          return
        }
        void api.openExternal(url)
          .then(() => { if (active) postJsonRpcResult(target, requestId, { isError: false }) })
          .catch((error) => {
            notifyError(`${t.chatMsgOpenLinkFailed}${String(error)}`)
            if (active) postJsonRpcResult(target, requestId, { isError: true })
          })
        return
      }

      if (method === 'ui/request-display-mode') {
        const requested = params?.mode
        if (requested === 'inline') {
          closeFullscreen()
          postJsonRpcResult(target, requestId, { mode: 'inline' })
        } else if (requested === 'fullscreen') {
          if (fullscreen) {
            postJsonRpcResult(target, requestId, { mode: 'fullscreen' })
          } else if (navigator.userActivation?.isActive) {
            openFullscreen()
            postJsonRpcResult(target, requestId, { mode: 'fullscreen' })
          } else {
            postJsonRpcResult(target, requestId, { mode: 'inline' })
          }
        } else {
          postJsonRpcResult(target, requestId, { mode: fullscreen ? 'fullscreen' : 'inline' })
        }
        return
      }

      // 未声明 updateModelContext 能力的方法统一落到下面的 method-not-found 分支如实报错，
      // 而不是假成功地吞掉上下文。
      postJsonRpcError(target, requestId, -32601, `Method not found: ${method}`)
    }

    window.addEventListener('message', onMessage)
    return () => {
      active = false
      window.removeEventListener('message', onMessage)
    }
  }, [previewUrl, fullscreen, openFullscreen, closeFullscreen, onSendPrompt, parsedArguments, origin, reference.toolName, reference.toolResult, t.chatMsgOpenLinkFailed, toolCallId])

  if (failed) return fallback

  const renderIframe = (ref: Ref<HTMLIFrameElement>, src: string, className: string, isDialog: boolean, frameHeight?: number) => (
    <iframe
      ref={ref}
      title={reference.title}
      src={src}
      sandbox="allow-scripts allow-forms"
      referrerPolicy="no-referrer"
      className={className}
      style={frameHeight === undefined ? undefined : { height: frameHeight }}
      onLoad={(event) => {
        const bridge = isDialog ? dialogBridgeRef.current : inlineBridgeRef.current
        bridge.loadCount += 1
        if (bridge.loadCount > 1) {
          bridge.disconnected = true
          if (!isDialog) activeInlineWindowRef.current = null
          return
        }
        if (!isDialog) activeInlineWindowRef.current = event.currentTarget.contentWindow
        syncThemeAndContext(event.currentTarget.contentWindow, isDialog ? 'fullscreen' : 'inline')
      }}
      onError={() => {
        if (isDialog) closeFullscreen()
        setFailed(true)
      }}
    />
  )

  return (
    <>
      <div
        className={`group/html not-prose relative my-3${prefersBorder ? ' overflow-hidden rounded-[var(--radius-md)] border border-[var(--theme-surface-border)]' : ''}`}
        data-chat-async-pending={measured ? undefined : 'true'}
      >
        {loading || !inlineSrc ? (
          <div role="status" className="p-4 text-[13px] text-[var(--text-muted)]" style={{ minHeight: 96 }}>
            {t.chatMsgPageLoading}
          </div>
        ) : (
          renderIframe(frameRef, inlineSrc, 'block w-full border-0 bg-transparent', false, height)
        )}
        <div className="absolute right-1 top-1 flex gap-0.5 rounded-md bg-[var(--theme-surface)] opacity-0 shadow-sm transition-opacity focus-within:opacity-100 group-hover/html:opacity-100">
          <IconButton size="sm" onClick={() => setReloadNonce((n) => n + 1)} label={t.chatMcpAppReload} disabled={loading}>
            <RotateCw size={14} strokeWidth={2} />
          </IconButton>
          <IconButton size="sm" onClick={openFullscreen} label={t.chatMsgFullscreen} disabled={!previewUrl}>
            <Maximize2 size={14} strokeWidth={2} />
          </IconButton>
        </div>
      </div>
      {fullscreen && fullscreenSrc ? (
        <dialog
          ref={dialogRef}
          className="kv-modal kv-html-preview-full"
          aria-label={reference.title}
          onClose={closeFullscreen}
          onClick={(event) => { if (event.target === event.currentTarget) dialogRef.current?.close() }}
        >
          <div className="flex justify-end">
            <IconButton size="sm" onClick={() => dialogRef.current?.close()} label={t.chatMsgClose}>
              <X size={14} strokeWidth={2} />
            </IconButton>
          </div>
          {renderIframe(dialogFrameRef, fullscreenSrc, 'min-h-0 w-full flex-1 border-0 bg-transparent', true)}
        </dialog>
      ) : null}
    </>
  )
}
