import { memo, useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import {
  AlertCircle,
  AlertTriangle,
  ArrowDown,
  ArrowLeft,
  ArrowUp,
  BookOpen,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  CornerDownLeft,
  Languages,
  Lightbulb,
  Link2,
  ListTree,
  MessageCircleQuestion,
  RotateCcw,
  Square,
  TextQuote,
  Trash2,
  X,
} from 'lucide-react'
import { environmentView, subscribeEnvironmentView } from '../../api/environmentView'
import { peekSettings, subscribeSettings } from '../../api/settingsCache'
import type { Settings } from '../../api/tauri'
import { i18n, type Lang } from '../../components/i18n'
import { Button, IconButton } from '../../components/Button'
import { Select } from '../../settings/public/controls'
import { isProviderEnabled } from '../../settings/public/providers'
import { copyToClipboard } from '../../utils/clipboard'
import { chatApi, type SideAskTurnInput } from '../api'
import { ChatMarkdown } from '../ChatMarkdown'
import { MarkdownStreamingContext } from '../markdown/markdownStreaming'
import { insertIntoComposer } from '../composerInsert'
import { asThinkingLevel, loadLastSideAskModel, saveLastSideAskModel, type SideAskModelPreference } from '../composer/composerPreferences'
import { ModelSelector } from '../ModelSelector'
import { isMac } from '../platform'
import type { ThinkingLevel } from '../types'
import { useThinkingLevel } from '../composer/useThinkingLevel'
import {
  applySideAskStreamEvent,
  bindSideAskRequest,
  createEmptySideAskSession,
  ensureSideAskStreamListener,
  getOrCreateSideAskSession,
  hasBoundSideAskRequest,
  isSideAskRequestCancelled,
  markSideAskRequestCancelling,
  sideAskSessionKeyFor,
  unbindSideAskRequest,
  updateSideAskSession,
  useSideAskSession,
  type DockSideAskRequest,
  type SideAskMessage,
} from './sideAskStore'

export type { DockSideAskRequest, SideAskMessage } from './sideAskStore'

function resolveFallbackChatModel(settings: Settings | null): { providerId: string; model: string } {
  if (!settings) return { providerId: '', model: '' }
  const providers = settings.providers ?? []
  const enabledProviders = providers.filter(isProviderEnabled)
  const chatDefault = settings.defaultModels?.chat
  if (chatDefault?.providerId && chatDefault?.model) {
    const matched = enabledProviders.find((p) => p.id === chatDefault.providerId)
    if (matched) return { providerId: matched.id, model: chatDefault.model }
  }
  for (const provider of enabledProviders) {
    const models = provider.enabledModels.length > 0 ? provider.enabledModels : provider.availableModels
    const first = models.find((m) => m.trim().length > 0)
    if (first) return { providerId: provider.id, model: first }
  }
  return { providerId: '', model: '' }
}

function deriveSideAskTitle(messages: readonly SideAskMessage[], pendingQuote: string | null, fallback: string): string {
  const firstUser = messages.find((m) => m.role === 'user')
  const raw = firstUser?.content.trim() || firstUser?.quotedText?.trim() || pendingQuote?.trim() || ''
  if (!raw) return fallback
  const singleLine = raw.replace(/\s+/g, ' ')
  return singleLine.length > 26 ? `${singleLine.slice(0, 26)}…` : singleLine
}

function buildBringBackSummary(messages: readonly SideAskMessage[], lang: Lang): string {
  const completedAssistants = messages.filter(
    (m) => m.role === 'assistant' && !m.streaming && !m.error && m.content.trim().length > 0,
  )
  if (completedAssistants.length === 0) return ''
  // 单轮或多轮时，以最后一条完整结论为主，附带紧邻用户问题便于主对话理解上下文。
  const lastAssistant = completedAssistants[completedAssistants.length - 1]
  const lastIdx = messages.lastIndexOf(lastAssistant)
  const prevUser = lastIdx > 0 && messages[lastIdx - 1]?.role === 'user' ? messages[lastIdx - 1] : null
  const answer = lastAssistant.content.trim()
  const rawQuestion = prevUser?.content.trim()
    || (prevUser?.quotedText?.trim()
      ? (prevUser.quotedText.trim().length > 120
        ? `${prevUser.quotedText.trim().slice(0, 120)}…`
        : prevUser.quotedText.trim())
      : '')
  if (!rawQuestion) return answer
  const qLabel = lang === 'en' ? 'Side question' : '旁路提问'
  const aLabel = lang === 'en' ? 'Conclusion' : '结论'
  const sep = lang === 'en' ? ': ' : '：'
  const blockSep = lang === 'en' ? ':' : '：'
  return `${qLabel}${sep}${rawQuestion}\n\n${aLabel}${blockSep}\n${answer}`
}

function ReasoningBlock({
  reasoning,
  streaming,
  hasContent,
  lang,
  conversationId,
}: {
  conversationId: string | null
  reasoning: string
  streaming?: boolean
  hasContent: boolean
  lang: Lang
}) {
  const t = i18n[lang]
  const [manualExpanded, setManualExpanded] = useState<boolean | null>(null)
  const expanded = manualExpanded ?? Boolean(streaming && !hasContent)

  return (
    <div className="kv-side-ask__reasoning">
      <button
        type="button"
        onClick={() => setManualExpanded(!expanded)}
        aria-expanded={expanded}
        className="kv-side-ask__reasoning-trigger"
      >
        {expanded ? <ChevronDown size={13} strokeWidth={1.85} /> : <ChevronRight size={13} strokeWidth={1.85} />}
        <span className={streaming && !hasContent ? 'reasoning-shimmer-text' : ''}>
          {streaming && !hasContent ? t.sideAskThinking : t.sideAskReasoningTitle}
        </span>
      </button>
      {expanded && (
        <div className="kv-side-ask__reasoning-body reasoning-scroll-box custom-scrollbar">
          <ChatMarkdown content={reasoning} variant="reasoning" conversationId={conversationId} />
        </div>
      )}
    </div>
  )
}

interface SideAskPanelProps {
  draftScope?: string
  active: boolean
  lang: Lang
  conversationId: string | null
  /** 主对话是否已有可引用的历史消息；未传时默认按 conversationId 是否存在判断。 */
  hasConversationContext?: boolean
  defaultProviderId: string
  defaultModel: string
  defaultThinkingLevel?: ThinkingLevel | null
  request: DockSideAskRequest
  /** 消费完单次划词/快捷键请求后通知宿主清空，防止面板卸载重挂或切会话时重放旧引用。 */
  onRequestHandled?: (nonce: number) => void
  /** Bot 对话中临时切入旁路提问时，提供一键返回 Bot 主页的入口。 */
  onBack?: () => void
}

export const SideAskPanel = memo(function SideAskPanel({
  active,
  lang,
  conversationId,
  hasConversationContext,
  defaultProviderId,
  defaultModel,
  defaultThinkingLevel = null,
  draftScope,
  request,
  onRequestHandled,
  onBack,
}: SideAskPanelProps) {
  const t = i18n[lang]
  const sessionKey = sideAskSessionKeyFor(conversationId, draftScope)
  const session = useSideAskSession(sessionKey)
  const scrollRef = useRef<HTMLDivElement>(null)
  const textareaRef = useRef<HTMLTextAreaElement>(null)
  const stickToBottomRef = useRef(true)
  const lastHandledNonceRef = useRef(0)
  const broughtBackTimerRef = useRef<number | null>(null)
  const copiedTimerRef = useRef<number | null>(null)
  const quotedTimerRef = useRef<number | null>(null)
  const cancelRetryTimersRef = useRef<number[]>([])
  const [copiedId, setCopiedId] = useState<string | null>(null)
  const [quotedId, setQuotedId] = useState<string | null>(null)
  const [broughtBack, setBroughtBack] = useState(false)
  const [isScrolled, setIsScrolled] = useState(false)
  const [showScrollToBottom, setShowScrollToBottom] = useState(false)
  const settings = useSyncExternalStore(subscribeSettings, peekSettings)
  const envRevision = useSyncExternalStore(subscribeEnvironmentView, () => environmentView().revision)
  const [manualState, setManualState] = useState<{ revision: number; value: SideAskModelPreference | null }>(() => ({
    revision: environmentView().revision,
    value: loadLastSideAskModel(),
  }))
  const manualModel = manualState.revision === envRevision ? manualState.value : loadLastSideAskModel()

  useEffect(() => {
    setManualState((prev) => (prev.revision === envRevision ? prev : { revision: envRevision, value: loadLastSideAskModel() }))
  }, [envRevision])

  const mainModel = defaultProviderId && defaultModel
    ? { providerId: defaultProviderId, model: defaultModel }
    : resolveFallbackChatModel(settings)
  const savedProvider = settings?.providers?.find((provider) => provider.id === manualModel?.providerId)
  const savedProviderModels = savedProvider
    ? (savedProvider.enabledModels.length > 0 ? savedProvider.enabledModels : savedProvider.availableModels)
    : []
  const savedModelSelectable = Boolean(
    savedProvider
    && isProviderEnabled(savedProvider)
    && manualModel
    && savedProviderModels.includes(manualModel.model),
  )
  const selectedModel = !settings || savedModelSelectable ? manualModel : null
  const { providerId: effectiveProviderId, model: effectiveModel } = selectedModel ?? mainModel
  const requestedThinkingLevel = selectedModel ? selectedModel.thinkingLevel : defaultThinkingLevel
  const thinking = useThinkingLevel({
    enabled: active && Boolean(effectiveModel),
    value: requestedThinkingLevel,
    currentProviderId: effectiveProviderId,
    currentModel: effectiveModel,
    coerceUnavailable: true,
    lang,
  })
  const effectiveThinkingLevel = thinking.loaded
    ? thinking.hidden ? null : thinking.effective
    : requestedThinkingLevel

  const rememberModel = useCallback((selection: SideAskModelPreference) => {
    setManualState({ revision: environmentView().revision, value: selection })
    saveLastSideAskModel(selection)
  }, [])

  // A model change carries the current effort into the new model's capability check.
  // Only an explicit Side Ask choice belonging to the active environment is remembered.
  useEffect(() => {
    if (manualState.revision !== envRevision) return
    if (selectedModel && thinking.loaded && selectedModel.thinkingLevel !== effectiveThinkingLevel) {
      rememberModel({ ...selectedModel, thinkingLevel: effectiveThinkingLevel })
    }
  }, [effectiveThinkingLevel, envRevision, manualState.revision, selectedModel, rememberModel, thinking.loaded])

  const isStreaming = session.activeRequestId !== null
  const isCancelling = isStreaming && session.cancellingRequestId === session.activeRequestId
  const canUseConversationContext = Boolean(conversationId) && (hasConversationContext ?? true)

  useEffect(() => {
    void ensureSideAskStreamListener()
  }, [])

  // 切换主对话会话时复位滚动跟随状态并清理临时提示定时器。
  useEffect(() => {
    stickToBottomRef.current = true
    setBroughtBack(false)
    setQuotedId(null)
    setIsScrolled(false)
    setShowScrollToBottom(false)
    if (broughtBackTimerRef.current !== null) {
      window.clearTimeout(broughtBackTimerRef.current)
      broughtBackTimerRef.current = null
    }
    return () => {
      if (broughtBackTimerRef.current !== null) {
        window.clearTimeout(broughtBackTimerRef.current)
        broughtBackTimerRef.current = null
      }
      if (copiedTimerRef.current !== null) {
        window.clearTimeout(copiedTimerRef.current)
        copiedTimerRef.current = null
      }
      if (quotedTimerRef.current !== null) {
        window.clearTimeout(quotedTimerRef.current)
        quotedTimerRef.current = null
      }
      for (const timer of cancelRetryTimersRef.current) {
        window.clearTimeout(timer)
      }
      cancelRetryTimersRef.current = []
    }
  }, [sessionKey])

  // 处理来自划词浮条或全局快捷键的旁路提问请求。
  useEffect(() => {
    if (!request || request.nonce === lastHandledNonceRef.current) return
    lastHandledNonceRef.current = request.nonce
    if (request.quote) {
      updateSideAskSession(sessionKey, (prev) => ({
        ...prev,
        pendingQuote: request.quote ?? null,
        sourceMessageId: request.sourceMessageId ?? null,
      }))
    }
    onRequestHandled?.(request.nonce)
    const raf = window.requestAnimationFrame(() => {
      textareaRef.current?.focus({ preventScroll: true })
    })
    return () => window.cancelAnimationFrame(raf)
  }, [onRequestHandled, request, sessionKey])

  // 面板激活且聚焦为空时把焦点放到输入框。
  useEffect(() => {
    if (!active) return
    const timer = window.requestAnimationFrame(() => {
      if (document.activeElement === document.body) {
        textareaRef.current?.focus({ preventScroll: true })
      }
    })
    return () => window.cancelAnimationFrame(timer)
  }, [active])

  // 自适应输入框高度。
  useEffect(() => {
    const el = textareaRef.current
    if (!el) return
    el.style.height = 'auto'
    el.style.height = `${Math.min(el.scrollHeight, 136)}px`
  }, [session.draft])

  // 新内容到达时若用户在底部则自动跟随滚动。
  const lastMsg = session.messages[session.messages.length - 1]
  const streamSignature = `${session.messages.length}:${lastMsg?.content.length ?? 0}:${lastMsg?.reasoning?.length ?? 0}`
  useEffect(() => {
    if (!stickToBottomRef.current) return
    const el = scrollRef.current
    if (!el) return
    el.scrollTop = el.scrollHeight
  }, [streamSignature, sessionKey])

  const handleScroll = useCallback(() => {
    const el = scrollRef.current
    if (!el) return
    const distance = el.scrollHeight - el.scrollTop - el.clientHeight
    stickToBottomRef.current = distance < 48
    setIsScrolled(el.scrollTop > 4)
    setShowScrollToBottom(distance > 96)
  }, [])

  const scrollToBottom = useCallback(() => {
    const el = scrollRef.current
    if (!el) return
    stickToBottomRef.current = true
    setShowScrollToBottom(false)
    if (typeof el.scrollTo === 'function') {
      el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' })
    } else {
      el.scrollTop = el.scrollHeight
    }
  }, [])

  const quickPrompts = useMemo(() => ([
    { id: 'explain', label: t.sideAskQuickExplain, prompt: t.sideAskQuickExplainPrompt, icon: BookOpen },
    { id: 'example', label: t.sideAskQuickExample, prompt: t.sideAskQuickExamplePrompt, icon: Lightbulb },
    { id: 'translate', label: t.sideAskQuickTranslate, prompt: t.sideAskQuickTranslatePrompt, icon: Languages },
    { id: 'summary', label: t.sideAskQuickSummary, prompt: t.sideAskQuickSummaryPrompt, icon: ListTree },
  ]), [t])

  const submitQuestion = useCallback(async (overrideQuestion?: string, retryFromHistory?: SideAskMessage[]) => {
    const current = getOrCreateSideAskSession(sessionKey)
    if (current.activeRequestId) return

    const questionText = (overrideQuestion ?? current.draft).trim()
    const quoteToUse = retryFromHistory ? null : current.pendingQuote?.trim() || null
    const sourceMessageIdToUse = retryFromHistory ? null : current.sourceMessageId
    if (!retryFromHistory && !questionText && !quoteToUse) return

    stickToBottomRef.current = true

    const originRevision = environmentView().revision
    const requestId = `side-ask-${crypto.randomUUID()}`
    const assistantId = `sa-asst-${crypto.randomUUID()}`

    let baseMessages: SideAskMessage[]
    if (retryFromHistory) {
      baseMessages = retryFromHistory
    } else {
      const userMessage: SideAskMessage = {
        id: `sa-user-${crypto.randomUUID()}`,
        role: 'user',
        content: questionText,
        ...(quoteToUse ? { quotedText: quoteToUse } : {}),
        ...(sourceMessageIdToUse ? { sourceMessageId: sourceMessageIdToUse } : {}),
      }
      baseMessages = [...current.messages, userMessage]
    }

    const requestSourceMessageId = [...baseMessages]
      .reverse()
      .find((m) => m.role === 'user')
      ?.sourceMessageId ?? null

    const assistantPlaceholder: SideAskMessage = {
      id: assistantId,
      role: 'assistant',
      content: '',
      streaming: true,
    }

    bindSideAskRequest(requestId, sessionKey, assistantId)
    updateSideAskSession(sessionKey, (prev) => ({
      ...prev,
      messages: [...baseMessages, assistantPlaceholder],
      pendingQuote: retryFromHistory ? prev.pendingQuote : null,
      sourceMessageId: retryFromHistory ? prev.sourceMessageId : null,
      draft: overrideQuestion !== undefined || retryFromHistory ? prev.draft : '',
      activeRequestId: requestId,
      cancellingRequestId: null,
    }))

    const turns: SideAskTurnInput[] = baseMessages
      .filter((msg) => msg.role === 'user' || (msg.role === 'assistant' && !msg.error && msg.content.trim().length > 0))
      .map((msg) => ({
        role: msg.role,
        content: msg.content,
        ...(msg.quotedText ? { quotedText: msg.quotedText } : {}),
      }))

    try {
      await ensureSideAskStreamListener()
      if (!hasBoundSideAskRequest(requestId)) return
      // 若用户在等待流监听就绪期间已点「停止」，直接本地收尾，不再发起后端请求。
      if (isSideAskRequestCancelled(requestId)) {
        applySideAskStreamEvent({
          requestId,
          kind: 'done',
          reason: 'cancelled',
        })
        return
      }
      const result = await chatApi.sideAskStream({
        requestId,
        conversationId,
        includeConversationContext: canUseConversationContext && current.includeContext,
        sourceMessageId: requestSourceMessageId,
        providerId: effectiveProviderId || null,
        model: effectiveModel || null,
        thinkingLevel: effectiveThinkingLevel,
        messages: turns,
      })

      if (hasBoundSideAskRequest(requestId)) {
        applySideAskStreamEvent({
          requestId,
          kind: 'done',
          reason: result.reason,
          full: result.content,
          reasoning: result.reasoning,
          providerId: result.providerId,
          model: result.model,
        })
      }
    } catch (err) {
      if (!hasBoundSideAskRequest(requestId)) return
      const envChanged = environmentView().revision !== originRevision
      if (envChanged || isSideAskRequestCancelled(requestId)) {
        applySideAskStreamEvent({
          requestId,
          kind: 'done',
          reason: 'cancelled',
        })
        return
      }
      const message = typeof err === 'string'
        ? err
        : err instanceof Error
          ? err.message
          : t.sideAskFailedFallback
      applySideAskStreamEvent({
        requestId,
        kind: 'done',
        reason: 'error',
        error: message,
      })
    }
  }, [canUseConversationContext, conversationId, effectiveModel, effectiveProviderId, effectiveThinkingLevel, sessionKey, t.sideAskFailedFallback])

  const handleStop = useCallback(() => {
    const activeId = getOrCreateSideAskSession(sessionKey).activeRequestId
    if (!activeId) return
    markSideAskRequestCancelling(activeId)
    const sendCancel = (remainingRetries: number) => {
      if (!hasBoundSideAskRequest(activeId)) return
      void chatApi.cancelSideAsk(activeId).then((cancelled) => {
        if (!cancelled && remainingRetries > 0 && hasBoundSideAskRequest(activeId)) {
          const timer = window.setTimeout(() => {
            cancelRetryTimersRef.current = cancelRetryTimersRef.current.filter((id) => id !== timer)
            sendCancel(remainingRetries - 1)
          }, 150)
          cancelRetryTimersRef.current.push(timer)
        }
      }).catch(() => {})
    }
    sendCancel(2)
  }, [sessionKey])

  const handleClear = useCallback(() => {
    const activeId = getOrCreateSideAskSession(sessionKey).activeRequestId
    if (activeId) {
      unbindSideAskRequest(activeId)
      void chatApi.cancelSideAsk(activeId)
    }
    updateSideAskSession(sessionKey, (prev) => ({
      ...createEmptySideAskSession(),
      includeContext: prev.includeContext,
    }))
  }, [sessionKey])

  const handleRetryLast = useCallback(() => {
    const current = getOrCreateSideAskSession(sessionKey)
    if (current.activeRequestId || current.messages.length === 0) return
    const last = current.messages[current.messages.length - 1]
    const history = last.role === 'assistant'
      ? current.messages.slice(0, -1)
      : current.messages
    if (history.length === 0) return
    void submitQuestion(undefined, history)
  }, [sessionKey, submitQuestion])

  const handleCopy = useCallback(async (msg: SideAskMessage) => {
    if (!msg.content) return
    await copyToClipboard(msg.content)
    if (copiedTimerRef.current !== null) {
      window.clearTimeout(copiedTimerRef.current)
    }
    setCopiedId(msg.id)
    copiedTimerRef.current = window.setTimeout(() => {
      copiedTimerRef.current = null
      setCopiedId((current) => (current === msg.id ? null : current))
    }, 1500)
  }, [])

  const handleQuoteToMainChat = useCallback((msgId: string, content: string) => {
    const trimmed = content.trim()
    if (!trimmed) return
    if (!insertIntoComposer(trimmed)) return
    if (quotedTimerRef.current !== null) {
      window.clearTimeout(quotedTimerRef.current)
    }
    setQuotedId(msgId)
    quotedTimerRef.current = window.setTimeout(() => {
      quotedTimerRef.current = null
      setQuotedId((current) => (current === msgId ? null : current))
    }, 1500)
  }, [])

  const canBringBack = useMemo(
    () => session.messages.some((m) => m.role === 'assistant' && !m.streaming && !m.error && m.content.trim().length > 0),
    [session.messages],
  )

  const handleBringBack = useCallback(() => {
    const summary = buildBringBackSummary(getOrCreateSideAskSession(sessionKey).messages, lang)
    if (!summary) return
    if (!insertIntoComposer(summary)) return
    if (broughtBackTimerRef.current !== null) {
      window.clearTimeout(broughtBackTimerRef.current)
    }
    setBroughtBack(true)
    broughtBackTimerRef.current = window.setTimeout(() => {
      broughtBackTimerRef.current = null
      setBroughtBack(false)
    }, 1500)
  }, [lang, sessionKey])

  const headerTitle = useMemo(
    () => deriveSideAskTitle(session.messages, session.pendingQuote, t.dockTabSideAsk),
    [session.messages, session.pendingQuote, t.dockTabSideAsk],
  )
  const shortcutHint = isMac ? '⌘E' : 'Ctrl+E'
  const canClear = session.messages.length > 0 || Boolean(session.pendingQuote)
  const canSend = !isStreaming && (session.draft.trim().length > 0 || Boolean(session.pendingQuote?.trim()))
  const hasTopicTitle = session.messages.length > 0 || Boolean(session.pendingQuote)

  return (
    <section
      className="kv-side-ask"
      aria-label={t.dockTabSideAsk}
    >
      {/* 极简 36px 单行标题栏：左标题，右「带回主对话」与清空；滚动后才浮出细底边 */}
      <header className={`kv-side-ask__header${isScrolled ? ' is-scrolled' : ''}`}>
        <div className="kv-side-ask__header-left">
          {onBack && (
            <IconButton
              label={t.sideAskBack}
              size="xs"
              variant="ghost"
              onClick={onBack}
            >
              <ArrowLeft size={13} />
            </IconButton>
          )}
          <h2
            className={`kv-side-ask__title${hasTopicTitle ? '' : ' is-placeholder'}`}
            title={headerTitle}
          >
            {headerTitle}
          </h2>
        </div>
        <div className="kv-side-ask__header-right">
          <button
            type="button"
            disabled={!canBringBack}
            title={canBringBack ? t.sideAskBringBackHint : t.sideAskBringBackDisabledHint}
            onClick={handleBringBack}
            className={`kv-side-ask__header-action${canBringBack ? ' is-ready' : ''}${broughtBack ? ' is-done' : ''}`}
          >
            {broughtBack ? <Check size={12} strokeWidth={2.2} aria-hidden="true" /> : <CornerDownLeft size={12} strokeWidth={1.9} aria-hidden="true" />}
            <span>{broughtBack ? t.sideAskBroughtBack : t.sideAskBringBack}</span>
          </button>
          <IconButton
            label={t.sideAskClear}
            size="xs"
            variant="ghost"
            disabled={!canClear}
            onClick={handleClear}
          >
            <Trash2 size={13} />
          </IconButton>
        </div>
      </header>

      {/* 纯净对话画布：安静留白 + 克制排版 */}
      <div className="kv-side-ask__body">
        <div
          ref={scrollRef}
          onScroll={handleScroll}
          className="kv-side-ask__scroll custom-scrollbar"
        >
          {session.messages.length === 0 ? (
            <div className="kv-side-ask__empty">
              <div className="kv-side-ask__empty-badge" aria-hidden="true">
                {session.pendingQuote
                  ? <TextQuote size={17} strokeWidth={1.7} />
                  : <MessageCircleQuestion size={17} strokeWidth={1.7} />}
              </div>
              <p className="kv-side-ask__empty-title">
                {session.pendingQuote ? t.sideAskPlaceholderWithQuote.replace(/…$/, '') : t.sideAskEmptyTitle}
              </p>
              <p className="kv-side-ask__empty-desc">
                {t.sideAskEmptySubtitle}
                {!session.pendingQuote && (
                  <kbd className="kv-side-ask__kbd">{shortcutHint}</kbd>
                )}
              </p>
              {session.pendingQuote && (
                <div className="kv-side-ask__quick-row">
                  {quickPrompts.map(({ id, label, prompt, icon: Icon }) => (
                    <button
                      key={id}
                      type="button"
                      onClick={() => void submitQuestion(prompt)}
                      className="kv-side-ask__quick-chip"
                    >
                      <Icon size={12} strokeWidth={1.8} className="kv-side-ask__quick-icon" aria-hidden="true" />
                      <span>{label}</span>
                    </button>
                  ))}
                </div>
              )}
            </div>
          ) : (
            <div className="kv-side-ask__thread">
              {session.messages.map((msg, idx) => {
                const isLastAssistant = msg.role === 'assistant' && idx === session.messages.length - 1
                if (msg.role === 'user') {
                  return (
                    <div key={msg.id} className="kv-side-ask__user-row">
                      <div className="kv-side-ask__user-bubble chat-user-bubble">
                        {msg.quotedText && (
                          <div className="kv-side-ask__msg-quote" title={msg.quotedText}>
                            {msg.quotedText}
                          </div>
                        )}
                        <div className="kv-side-ask__user-text">
                          {msg.content || t.sideAskDefaultQuoteQuestion}
                        </div>
                      </div>
                    </div>
                  )
                }

                const isQuoted = quotedId === msg.id
                return (
                  <MarkdownStreamingContext.Provider key={msg.id} value={Boolean(msg.streaming)}>
                    <div className="kv-side-ask__assistant">
                      {msg.reasoning && (
                        <ReasoningBlock
                          reasoning={msg.reasoning}
                          conversationId={conversationId}
                          streaming={msg.streaming}
                          hasContent={msg.content.length > 0}
                          lang={lang}
                        />
                      )}
                      {msg.content ? (
                        <div className="kv-side-ask__markdown">
                          <ChatMarkdown content={msg.content} variant="lens" conversationId={conversationId} />
                        </div>
                      ) : msg.streaming ? (
                        <div className="kv-side-ask__thinking">
                          <span className="kv-side-ask__pulse-dots" aria-hidden="true">
                            <span />
                            <span />
                            <span />
                          </span>
                          <span className="reasoning-shimmer-text">{t.sideAskThinking}</span>
                        </div>
                      ) : null}
                      {msg.cancelled && (
                        <p className="kv-side-ask__status">{t.sideAskStopped}</p>
                      )}
                      {msg.truncated && !msg.cancelled && !msg.error && (
                        <p className="kv-side-ask__status kv-side-ask__status--warn">
                          <AlertTriangle size={12} strokeWidth={1.9} aria-hidden="true" />
                          <span>{t.sideAskTruncated}</span>
                        </p>
                      )}
                      {!msg.streaming && !msg.content && !msg.cancelled && !msg.error && (
                        <p className="kv-side-ask__status kv-side-ask__status--warn">
                          <AlertTriangle size={12} strokeWidth={1.9} aria-hidden="true" />
                          <span>{t.sideAskEmptyReply}</span>
                        </p>
                      )}
                      {msg.error && (
                        <div className="kv-side-ask__error">
                          <AlertCircle size={14} strokeWidth={1.9} className="kv-side-ask__error-icon" aria-hidden="true" />
                          <span className="min-w-0 flex-1 break-words">{msg.error}</span>
                          {isLastAssistant && !isStreaming && (
                            <Button size="sm" variant="ghost" onClick={handleRetryLast}>
                              {t.sideAskRetry}
                            </Button>
                          )}
                        </div>
                      )}
                      {!msg.streaming && (msg.content || (isLastAssistant && !isStreaming && !msg.error)) && (
                        <div className="kv-side-ask__actions">
                          {msg.content && (
                            <IconButton
                              label={copiedId === msg.id ? t.sideAskCopied : t.sideAskCopy}
                              size="xs"
                              variant="ghost"
                              onClick={() => void handleCopy(msg)}
                            >
                              {copiedId === msg.id ? <Check size={12} /> : <Copy size={12} />}
                            </IconButton>
                          )}
                          {isLastAssistant && !isStreaming && !msg.error && (
                            <IconButton
                              label={t.sideAskRetry}
                              size="xs"
                              variant="ghost"
                              onClick={handleRetryLast}
                            >
                              <RotateCcw size={12} />
                            </IconButton>
                          )}
                          {msg.content && (
                            <button
                              type="button"
                              onClick={() => handleQuoteToMainChat(msg.id, msg.content)}
                              className={`kv-side-ask__quote-back${isQuoted ? ' is-done' : ''}`}
                            >
                              {isQuoted
                                ? <Check size={11} strokeWidth={2.2} aria-hidden="true" />
                                : <CornerDownLeft size={11} strokeWidth={2} aria-hidden="true" />}
                              <span>{isQuoted ? t.sideAskQuotedToMain : t.sideAskQuoteToMain}</span>
                            </button>
                          )}
                        </div>
                      )}
                    </div>
                  </MarkdownStreamingContext.Provider>
                )
              })}
            </div>
          )}
        </div>

        {showScrollToBottom && session.messages.length > 0 && (
          <button
            type="button"
            aria-label={t.sideAskScrollToBottom}
            title={t.sideAskScrollToBottom}
            onClick={scrollToBottom}
            className="kv-side-ask__scroll-bottom"
          >
            <ArrowDown size={13} strokeWidth={2} aria-hidden="true" />
          </button>
        )}
      </div>

      {/* 嵌入式底部输入卡：与主聊天输入框同构（引用卡片 → 快捷动作 → 编辑区 → 模型与上下文工具栏 + 发送圆钮） */}
      <div className="kv-side-ask__composer-wrap">
        <div className="kv-side-ask__composer chat-composer-shell">
          {session.pendingQuote && (
            <div className="kv-side-ask__composer-quote-block">
              <div className="kv-quote-chip kv-side-ask__quote-chip">
                <TextQuote size={13} className="kv-quote-chip-icon" aria-hidden="true" />
                <span className="kv-quote-chip-text" title={session.pendingQuote}>
                  {session.pendingQuote}
                </span>
                <IconButton
                  size="xs"
                  label={t.sideAskRemoveQuote}
                  onClick={() => updateSideAskSession(sessionKey, (prev) => ({ ...prev, pendingQuote: null, sourceMessageId: null }))}
                >
                  <X size={12} />
                </IconButton>
              </div>
              {session.messages.length > 0 && !session.draft.trim() && !isStreaming && (
                <div className="kv-side-ask__inline-chips">
                  {quickPrompts.map(({ id, label, prompt, icon: Icon }) => (
                    <button
                      key={id}
                      type="button"
                      onClick={() => void submitQuestion(prompt)}
                      className="kv-side-ask__quick-chip kv-side-ask__quick-chip--sm"
                    >
                      <Icon size={11} strokeWidth={1.8} className="kv-side-ask__quick-icon" aria-hidden="true" />
                      <span>{label}</span>
                    </button>
                  ))}
                </div>
              )}
            </div>
          )}

          <textarea
            ref={textareaRef}
            rows={1}
            value={session.draft}
            onChange={(e) => {
              const next = e.target.value
              updateSideAskSession(sessionKey, (prev) => ({ ...prev, draft: next }))
            }}
            onKeyDown={(e) => {
              if (e.nativeEvent.isComposing || e.keyCode === 229) return
              if (e.key === 'Enter' && !e.shiftKey) {
                e.preventDefault()
                if (canSend) void submitQuestion()
              }
            }}
            placeholder={session.pendingQuote ? t.sideAskPlaceholderWithQuote : t.sideAskPlaceholder}
            aria-label={t.sideAskInputLabel}
            className="kv-side-ask__textarea custom-scrollbar"
          />

          <div className="kv-side-ask__composer-footer">
            <div className="kv-side-ask__composer-tools">
              <div className="kv-side-ask__model-slot">
                <ModelSelector
                  portal
                  size="sm"
                  currentProviderId={effectiveProviderId}
                  currentModel={effectiveModel}
                  onModelChange={(providerId, model) => rememberModel({ providerId, model, thinkingLevel: effectiveThinkingLevel })}
                />
              </div>
              {thinking.loaded && !thinking.hidden && (
                <div className="shrink-0">
                  <Select
                    size="sm"
                    ariaLabel={t.chatThinkingEffort}
                    title={thinking.notice ?? t.chatThinkingLevel.replace('{level}', thinking.effectiveLabel)}
                    triggerLabel={thinking.effectiveLabel}
                    value={thinking.effective}
                    options={thinking.options}
                    onChange={(value) => rememberModel({
                      providerId: effectiveProviderId,
                      model: effectiveModel,
                      thinkingLevel: asThinkingLevel(value),
                    })}
                  />
                </div>
              )}
              {canUseConversationContext && (
                <button
                  type="button"
                  aria-pressed={session.includeContext}
                  title={session.includeContext ? t.sideAskContextOnHint : t.sideAskContextOffHint}
                  onClick={() => updateSideAskSession(sessionKey, (prev) => ({ ...prev, includeContext: !prev.includeContext }))}
                  className={`kv-side-ask__ctx-btn${session.includeContext ? ' is-active' : ''}`}
                >
                  <Link2 size={12} strokeWidth={1.9} aria-hidden="true" />
                  <span>{t.sideAskContextToggle}</span>
                </button>
              )}
            </div>

            {isStreaming ? (
              <button
                type="button"
                aria-label={t.sideAskStop}
                title={t.sideAskStop}
                disabled={isCancelling}
                onClick={handleStop}
                className="kv-side-ask__stop-btn"
              >
                <Square size={10} fill="currentColor" />
              </button>
            ) : (
              <button
                type="button"
                aria-label={t.sideAskSend}
                title={t.sideAskSend}
                disabled={!canSend}
                onClick={() => void submitQuestion()}
                className={`chat-composer-send kv-side-ask__send-btn${canSend ? ' is-ready' : ''}`}
              >
                <ArrowUp size={14} strokeWidth={1.9} />
              </button>
            )}
          </div>
        </div>
      </div>
    </section>
  )
})
