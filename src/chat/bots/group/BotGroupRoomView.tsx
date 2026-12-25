import {
  Fragment,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactNode,
} from 'react'
import {
  AlertCircle,
  ArrowUp,
  AtSign,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  CornerDownRight,
  Loader2,
  MessageSquarePlus,
  MessagesSquare,
  PauseCircle,
  Pencil,
  Play,
  Reply,
  RotateCw,
  Square,
  Terminal,
  Users,
  X,
} from 'lucide-react'
import { api, isTauriRuntime } from '../../../api/tauri'
import type {
  BotGroupMessage,
  BotGroupReplyMode,
  BotGroupRoom,
  BotGroupTurn,
  BotSummary,
} from '../../../api/botContracts'
import { Button, IconButton } from '../../../components/Button'
import { notifyError } from '../../../components/appNoticeStore'
import { confirmDialog } from '../../../components/dialogQueue'
import type { Lang } from '../../../components/i18n'
import { copyToClipboard } from '../../../utils/clipboard'
import { ChatMarkdown } from '../../ChatMarkdown'
import { ChatTitlebarActions } from '../../ChatTitlebarActions'
import { PendingInteractionSlot } from '../../PendingInteractionSlot'
import { botGroupHash, getRouteBotGroup, setHash } from '../../chatRoutes'
import { MarkdownStreamingContext } from '../../markdown/markdownStreaming'
import {
  chatTitlebarMacInsetClass,
  chatTitlebarRowClass,
  usesNativeTitlebar,
} from '../../platform'
import type { ConversationSelectionScope } from '../../Sidebar'
import type { ConversationListItem, ConversationSearchHit } from '../../types'
import { BotAvatar } from '../BotAvatar'
import {
  botErrorMessage,
  refreshBotsSnapshot,
  resolveBotInkColor,
  useBotsSnapshot,
} from '../botsStore'
import { BotGroupAvatarStack } from './BotGroupAvatar'
import { BotGroupModal } from './BotGroupModal'
import {
  applyMentionInsertion,
  computeGroupDraftAudience,
  detectActiveMentionQuery,
  prefixDraftWithMention,
  type GroupDraftAudience,
  type GroupMemberOption,
} from './groupMentions'
import {
  useBotGroupSeatLive,
  type BotGroupSeatLiveProjection,
} from './useBotGroupSeatLive'
import './botGroupRoom.css'

const PAGE_SIZE = 40

function formatTime(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return ''
  try {
    const d = new Date(ms * (ms < 1e12 ? 1000 : 1))
    return d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
  } catch {
    return ''
  }
}

function formatDuration(ms?: number | null): string | null {
  if (typeof ms !== 'number' || !Number.isFinite(ms) || ms <= 0) return null
  if (ms < 1000) return `${Math.round(ms)}ms`
  return `${(ms / 1000).toFixed(1)}s`
}

function generateGroupMessageId(): string {
  const rand =
    typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
      ? crypto.randomUUID().replace(/-/g, '')
      : `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 10)}`
  return `bgm_${rand}`
}

/** Highlights `@MemberName` and `@全体成员` / `@everyone` inline inside the user's own chat bubble. */
function renderUserTextWithMentions(
  text: string,
  members: readonly GroupMemberOption[],
  botById: ReadonlyMap<string, BotSummary>,
): ReactNode {
  if (!text.includes('@') && !text.includes('＠')) return text
  const tokens: Array<{ token: string; lower: string; bot?: BotSummary }> = [
    { token: '全体成员', lower: '全体成员' },
    { token: '所有人', lower: '所有人' },
    { token: 'everyone', lower: 'everyone' },
  ]
  for (const m of members) {
    if (m.name.trim()) {
      tokens.push({
        token: m.name.trim(),
        lower: m.name.trim().toLowerCase(),
        bot: botById.get(m.botId),
      })
    }
  }
  tokens.sort((a, b) => b.token.length - a.token.length)

  const lower = text.toLowerCase()
  const parts: ReactNode[] = []
  let cursor = 0
  let i = 0
  while (i < text.length) {
    const ch = text[i]
    if (ch !== '@' && ch !== '＠') {
      i += 1
      continue
    }
    const after = i + 1
    let hit: (typeof tokens)[number] | undefined
    for (const cand of tokens) {
      if (lower.startsWith(cand.lower, after)) {
        hit = cand
        break
      }
    }
    if (!hit) {
      i += 1
      continue
    }
    if (i > cursor) parts.push(text.slice(cursor, i))
    const rawMention = text.slice(i, after + hit.token.length)
    parts.push(
      <span key={`m-${i}`} className="kv-group-inline-mention">
        {hit.bot && (
          <BotAvatar
            avatar={hit.bot.avatar}
            color={hit.bot.color}
            size={13}
            roundedFull
          />
        )}
        <span>{rawMention}</span>
      </span>,
    )
    cursor = after + hit.token.length
    i = cursor
  }
  if (cursor < text.length) parts.push(text.slice(cursor))
  return parts.length > 0 ? parts : text
}

/** Orca-style compact reply-rule picker pill inside the floating chat composer. */
function GroupReplyModePicker({
  replyMode,
  audience,
  members,
  botById,
  zh,
  onSelectMode,
}: {
  replyMode: BotGroupReplyMode
  audience: GroupDraftAudience
  members: readonly GroupMemberOption[]
  botById: ReadonlyMap<string, BotSummary>
  zh: boolean
  onSelectMode: (mode: BotGroupReplyMode) => void
}) {
  const [open, setOpen] = useState(false)
  const nameById = useMemo(
    () => new Map(members.map((m) => [m.botId, m.name])),
    [members],
  )
  const targetNames = audience.botIds
    .map((id) => nameById.get(id))
    .filter((n): n is string => Boolean(n))

  const summaryText = useMemo(() => {
    if (audience.isCompact) {
      return targetNames.length === members.length
        ? (zh ? '压缩全员上下文' : 'Compact all')
        : (zh ? `压缩 ${targetNames.map((n) => `@${n}`).join('、')}` : `Compact ${targetNames.join(', ')}`)
    }
    if (targetNames.length === 0) {
      return zh ? '仅 @点名时回复' : 'Only when @mentioned'
    }
    if (targetNames.length === members.length && members.length > 1) {
      return zh ? `全部 ${members.length} 位回复` : `All ${members.length} reply`
    }
    return targetNames.map((n) => `@${n}`).join(zh ? '、' : ', ')
  }, [audience.isCompact, members.length, targetNames, zh])

  return (
    <div className="relative">
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label={zh ? '默认回复规则' : 'Default reply rule'}
        className="kv-group-reply-pill"
      >
        <span className="text-[var(--text-faint,var(--text-muted))]">
          {zh ? '回复:' : 'Replies:'}
        </span>
        <span className="truncate font-medium text-[var(--text)]">{summaryText}</span>
        <ChevronDown
          size={12}
          className={`shrink-0 transition-transform duration-[var(--kv-dur-fast)] ${
            open ? 'rotate-180' : ''
          }`}
        />
      </button>

      {open && (
        <>
          <div
            className="fixed inset-0 z-30"
            onClick={() => setOpen(false)}
            aria-hidden="true"
          />
          <div
            role="menu"
            className="kv-menu chat-motion-popover absolute bottom-full left-0 z-40 mb-2 w-60"
          >
            <div className="px-2.5 py-1.5 text-[11px] font-medium text-[var(--text-muted)]">
              {zh ? '未显式 @ 点名时默认谁回复' : 'Who replies by default'}
            </div>
            <button
              type="button"
              role="menuitemradio"
              aria-checked={replyMode.kind === 'all'}
              onClick={() => {
                onSelectMode({ kind: 'all' })
                setOpen(false)
              }}
              className="kv-menu-item flex w-full items-center gap-2.5"
            >
              <Users size={15} className="shrink-0 text-[var(--text-muted)]" />
              <span className="min-w-0 flex-1 truncate">
                {zh ? '全部成员并行回复' : 'All bots'}
              </span>
              {replyMode.kind === 'all' && <Check size={13.5} className="shrink-0" />}
            </button>
            <button
              type="button"
              role="menuitemradio"
              aria-checked={replyMode.kind === 'mentions'}
              onClick={() => {
                onSelectMode({ kind: 'mentions' })
                setOpen(false)
              }}
              className="kv-menu-item flex w-full items-center gap-2.5"
            >
              <AtSign size={15} className="shrink-0 text-[var(--text-muted)]" />
              <span className="min-w-0 flex-1 truncate">
                {zh ? '仅在 @点名时回复' : 'Only when @mentioned'}
              </span>
              {replyMode.kind === 'mentions' && <Check size={13.5} className="shrink-0" />}
            </button>
            {members.length > 0 && (
              <div className="my-1 border-t border-[var(--theme-surface-border)]" />
            )}
            {members.map((m) => {
              const b = botById.get(m.botId)
              const checked = replyMode.kind === 'bot' && replyMode.botId === m.botId
              return (
                <button
                  key={m.botId}
                  type="button"
                  role="menuitemradio"
                  aria-checked={checked}
                  onClick={() => {
                    onSelectMode({ kind: 'bot', botId: m.botId })
                    setOpen(false)
                  }}
                  className="kv-menu-item flex w-full items-center gap-2.5"
                >
                  {b ? (
                    <BotAvatar avatar={b.avatar} color={b.color} size={18} roundedFull />
                  ) : (
                    <Users size={14} />
                  )}
                  <span className="min-w-0 flex-1 truncate">{m.name}</span>
                  {checked && <Check size={13.5} className="shrink-0" />}
                </button>
              )
            })}
          </div>
        </>
      )}
    </div>
  )
}

/**
 * Pure chat-native Bot message row (Orca / Grok / Kivio MessageBubble style):
 * Left avatar + author header + hover actions + borderless Markdown prose.
 */
function BotGroupTurnRow({
  turn,
  bot,
  live,
  zh,
  onStopTurn,
  onMentionReply,
  onOpenBotHome,
}: {
  turn: BotGroupTurn
  bot?: BotSummary
  live?: BotGroupSeatLiveProjection
  zh: boolean
  onStopTurn: (botId: string) => void
  onMentionReply: (botName: string) => void
  onOpenBotHome?: (bot: BotSummary) => void
}) {
  const [traceExpanded, setTraceExpanded] = useState(false)
  const [copied, setCopied] = useState(false)

  const avatar = bot?.avatar ?? turn.avatar
  const color = bot?.color ?? turn.color ?? undefined
  const mascotId = avatar.kind === 'mascot' ? avatar.id : null
  const inkColor = resolveBotInkColor(color, mascotId)

  const isRunning = turn.status === 'running'
  const isPending = turn.status === 'pending'
  const isWaitingPaused = turn.status === 'waiting_paused'
  const isActive = isRunning || isPending || isWaitingPaused
  const activeLive = isRunning && live?.running ? live : undefined

  const settledContent = useMemo(() => {
    const rep = turn.reply?.trim() ?? ''
    const ans = turn.peerAnswer?.trim() ?? ''
    if (rep && ans && !rep.includes(ans)) return `${rep}\n\n${ans}`
    return rep || ans
  }, [turn.peerAnswer, turn.reply])

  const displayContent =
    activeLive && activeLive.text ? activeLive.text : settledContent
  const liveReasoning = activeLive?.reasoning ?? ''
  const liveTools = activeLive?.tools ?? []
  const hasTrace = liveReasoning.trim().length > 0 || liveTools.length > 0
  const durationLabel = formatDuration(turn.durationMs)

  if (turn.status === 'revoked') return null
  if (turn.status === 'completed' && turn.quiet && !displayContent.trim()) {
    return null
  }

  const handleCopy = () => {
    if (!displayContent.trim()) return
    void copyToClipboard(displayContent)
    setCopied(true)
    window.setTimeout(() => setCopied(false), 1400)
  }

  return (
    <article
      className="kv-group-bot-turn"
      style={{ ['--bot-ink' as string]: inkColor }}
    >
      {/* Left Avatar Column */}
      <button
        type="button"
        disabled={!bot || !onOpenBotHome}
        onClick={() => bot && onOpenBotHome?.(bot)}
        title={
          bot && onOpenBotHome
            ? (zh ? `打开 ${turn.botName} 的主对话` : `Open ${turn.botName}`)
            : turn.botName
        }
        className={`kv-group-bot-avatar-slot ${
          isRunning ? 'is-running' : ''
        } disabled:cursor-default`}
      >
        <BotAvatar
          avatar={avatar}
          color={color}
          size={28}
          paused={bot?.paused}
          roundedFull
        />
      </button>

      {/* Right Content Column */}
      <div className="min-w-0 flex-1">
        {/* Author Header & Hover Actions */}
        <div className="flex min-h-[24px] items-center justify-between gap-2">
          <div className="flex min-w-0 items-center gap-2">
            <span className="truncate text-[13.5px] font-semibold text-[var(--text)]">
              {turn.botName}
            </span>

            {isRunning && (
              <span className="inline-flex items-center gap-1.5 text-[12px] font-medium text-[var(--accent,#1d6bf0)]">
                <Loader2 size={11.5} className="animate-spin" />
                <span className="truncate">
                  {activeLive?.activeToolName
                    ? activeLive.activeToolName
                    : activeLive?.statusNote
                      ? activeLive.statusNote
                      : (zh ? '正在思考…' : 'Thinking…')}
                </span>
              </span>
            )}
            {isPending && (
              <span className="text-[12px] text-[var(--text-muted)]">
                {zh ? '等待响应…' : 'Starting…'}
              </span>
            )}
            {isWaitingPaused && (
              <span className="inline-flex items-center gap-1 rounded-full bg-warning/15 px-2 py-0.5 text-[11px] text-warning">
                <PauseCircle size={11} />
                {zh ? '已暂停，恢复后自动投递' : 'Paused'}
              </span>
            )}
            {turn.status === 'stopped' && (
              <span className="rounded-full bg-[color-mix(in_srgb,var(--text)_7%,transparent)] px-2 py-0.5 text-[11px] text-[var(--text-muted)]">
                {zh ? '已停止' : 'Stopped'}
              </span>
            )}
            {turn.status === 'failed' && (
              <span className="inline-flex items-center gap-1 text-[12px] text-danger">
                <AlertCircle size={12} />
                {zh ? '执行异常' : 'Failed'}
              </span>
            )}
            {turn.status === 'completed' && durationLabel && (
              <span className="text-[11.5px] tabular-nums text-[var(--text-faint,var(--text-muted))]">
                {durationLabel}
              </span>
            )}
          </div>

          {/* Hover-revealed clean icon actions (or always visible Stop while active) */}
          <div
            className={`kv-group-turn-actions flex shrink-0 items-center gap-0.5 ${
              isActive ? 'is-active' : ''
            }`}
          >
            {isActive ? (
              <IconButton
                size="xs"
                label={zh ? `停止 ${turn.botName}` : `Stop ${turn.botName}`}
                onClick={() => onStopTurn(turn.botId)}
              >
                <Square size={11.5} />
              </IconButton>
            ) : (
              <>
                {displayContent.trim().length > 0 && (
                  <IconButton
                    size="xs"
                    label={zh ? '复制回复' : 'Copy reply'}
                    onClick={handleCopy}
                  >
                    {copied ? <Check size={12.5} /> : <Copy size={12.5} />}
                  </IconButton>
                )}
                <IconButton
                  size="xs"
                  label={zh ? `追问 @${turn.botName}` : `Reply to @${turn.botName}`}
                  onClick={() => onMentionReply(turn.botName)}
                >
                  <Reply size={13} />
                </IconButton>
              </>
            )}
          </div>
        </div>

        {/* Collapsible Thinking & Tool Steps Trace */}
        {hasTrace && (
          <div className="mt-1">
            <button
              type="button"
              onClick={() => setTraceExpanded((v) => !v)}
              className="kv-group-trace-toggle"
            >
              {traceExpanded ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
              <Terminal size={11.5} />
              <span>
                {[
                  liveReasoning.trim() ? (zh ? '思考过程' : 'Reasoning') : null,
                  liveTools.length > 0
                    ? (zh
                        ? `${liveTools.length} 项工具调用`
                        : `${liveTools.length} tool call${liveTools.length > 1 ? 's' : ''}`)
                    : null,
                ]
                  .filter(Boolean)
                  .join(' · ')}
              </span>
            </button>
            {traceExpanded && (
              <div className="mt-1.5 space-y-2 rounded-xl bg-[color-mix(in_srgb,var(--text)_3.5%,transparent)] px-3.5 py-2.5 text-[12px] text-[var(--text-muted)]">
                {liveReasoning.trim().length > 0 && (
                  <MarkdownStreamingContext.Provider value={isRunning}>
                    <ChatMarkdown
                      content={liveReasoning}
                      conversationId={turn.conversationId}
                      variant="reasoning"
                    />
                  </MarkdownStreamingContext.Provider>
                )}
                {liveTools.length > 0 && (
                  <div className="space-y-1">
                    {liveTools.map((tool) => (
                      <div
                        key={tool.id}
                        className="flex items-center justify-between gap-2 font-mono text-[11.5px]"
                      >
                        <span className="truncate text-[var(--text)]">{tool.name}</span>
                        <span className="shrink-0 text-[11px] text-[var(--text-muted)]">
                          {tool.status}
                        </span>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            )}
          </div>
        )}

        {/* Borderless Conversational Markdown Body */}
        {displayContent.trim().length > 0 ? (
          <div className="mt-1 text-[14px] leading-[1.68] text-[var(--text)]">
            <MarkdownStreamingContext.Provider value={isRunning}>
              <ChatMarkdown content={displayContent} conversationId={turn.conversationId} />
            </MarkdownStreamingContext.Provider>
          </div>
        ) : turn.status === 'stopped' ? (
          <p className="mt-0.5 text-[13px] text-[var(--text-muted)]">
            {zh ? '在回复前已停止' : 'Stopped before replying'}
          </p>
        ) : null}

        {turn.error && (
          <div className="mt-2 rounded-xl border border-danger/25 bg-danger-soft px-3 py-2 text-[12.5px] text-danger">
            {turn.error}
          </div>
        )}
      </div>
    </article>
  )
}

export function BotGroupRoomView({
  lang,
  sidebarCollapsed,
  onExpandSidebar,
  onNewConversation,
  onSelectConversation,
}: {
  lang: Lang
  sidebarCollapsed: boolean
  onExpandSidebar: () => void
  onNewConversation: () => void
  onSelectConversation: (
    id: string,
    conversation?: ConversationListItem | ConversationSearchHit,
    scope?: ConversationSelectionScope,
  ) => void
}) {
  const zh = lang === 'zh'
  const { bots, groupRooms = [] } = useBotsSnapshot()
  const botById = useMemo(() => new Map(bots.map((b) => [b.id, b])), [bots])

  const [route, setRoute] = useState(() => getRouteBotGroup())
  useEffect(() => {
    const syncRoute = () => setRoute(getRouteBotGroup())
    window.addEventListener('hashchange', syncRoute)
    return () => window.removeEventListener('hashchange', syncRoute)
  }, [])

  const groupId = route?.groupId ?? groupRooms[0]?.id ?? ''
  const threadId = route?.threadId ?? null

  const snapshotRoom = useMemo(
    () => groupRooms.find((r) => r.id === groupId) ?? null,
    [groupId, groupRooms],
  )
  const [pageRoom, setPageRoom] = useState<BotGroupRoom | null>(null)
  const room = useMemo(() => {
    const matchingPage = pageRoom?.id === groupId ? pageRoom : null
    if (matchingPage && snapshotRoom) {
      return snapshotRoom.revision > matchingPage.revision ? snapshotRoom : matchingPage
    }
    return matchingPage ?? snapshotRoom
  }, [groupId, pageRoom, snapshotRoom])

  const [messages, setMessages] = useState<BotGroupMessage[]>([])
  const [hasEarlier, setHasEarlier] = useState(false)
  const [loading, setLoading] = useState(false)
  const [loadingEarlier, setLoadingEarlier] = useState(false)
  const [sending, setSending] = useState(false)
  const [continuingId, setContinuingId] = useState<string | null>(null)
  const [manageOpen, setManageOpen] = useState(false)
  const [createOpen, setCreateOpen] = useState(false)
  const [scrolledFromTop, setScrolledFromTop] = useState(false)

  // Sub-thread inline rename state
  const [renamingThreadId, setRenamingThreadId] = useState<string | null>(null)
  const [threadRenameDraft, setThreadRenameDraft] = useState('')
  const threadRenameInputRef = useRef<HTMLInputElement>(null)

  // Composer state
  const [draft, setDraft] = useState('')
  const [caretPos, setCaretPos] = useState(0)
  const [mentionIndex, setMentionIndex] = useState(0)
  const textareaRef = useRef<HTMLTextAreaElement>(null)
  const scrollerRef = useRef<HTMLDivElement>(null)
  const stickToBottomRef = useRef(true)

  // Auto-resize composer textarea height smoothly
  useLayoutEffect(() => {
    const el = textareaRef.current
    if (!el) return
    el.style.height = '0px'
    el.style.height = `${Math.min(176, Math.max(26, el.scrollHeight))}px`
  }, [draft])

  const loadLatestPage = useCallback(
    async (silent = false) => {
      if (!groupId || !isTauriRuntime()) return
      if (!silent) setLoading(true)
      try {
        const res = await api.botGroupRoomPage({
          groupId,
          threadId,
          limit: PAGE_SIZE,
        })
        setPageRoom(res.room)
        setMessages(res.messages)
        setHasEarlier(res.hasEarlier)
      } catch (err) {
        if (!silent) notifyError(botErrorMessage(err))
      } finally {
        if (!silent) setLoading(false)
      }
    },
    [groupId, threadId],
  )

  useEffect(() => {
    stickToBottomRef.current = true
    void loadLatestPage(false)
  }, [loadLatestPage])

  useEffect(() => {
    if (!groupId || !isTauriRuntime()) return
    let disposed = false
    let unsub: (() => void) | undefined
    void api
      .onBotGroupRoomChanged((changedGroupId) => {
        if (!disposed && changedGroupId === groupId) {
          void loadLatestPage(true)
        }
      })
      .then((fn) => {
        if (disposed) fn()
        else unsub = fn
      })
      .catch(() => {})
    return () => {
      disposed = true
      unsub?.()
    }
  }, [groupId, loadLatestPage])

  const loadEarlier = async () => {
    if (!groupId || loadingEarlier || !hasEarlier || messages.length === 0) return
    const earliestSeq = messages[0].sequence
    const scroller = scrollerRef.current
    const prevScrollHeight = scroller?.scrollHeight ?? 0
    setLoadingEarlier(true)
    try {
      const res = await api.botGroupRoomPage({
        groupId,
        threadId,
        beforeSequence: earliestSeq,
        limit: PAGE_SIZE,
      })
      setPageRoom(res.room)
      setHasEarlier(res.hasEarlier)
      setMessages((prev) => {
        const existing = new Set(prev.map((m) => m.id))
        const older = res.messages.filter((m) => !existing.has(m.id))
        return [...older, ...prev]
      })
      requestAnimationFrame(() => {
        if (scroller) {
          scroller.scrollTop += scroller.scrollHeight - prevScrollHeight
        }
      })
    } catch (err) {
      notifyError(botErrorMessage(err))
    } finally {
      setLoadingEarlier(false)
    }
  }

  const activeSeats = useMemo(() => {
    if (!room) return []
    if (!threadId) return room.members
    const thread = room.threads.find((t) => t.id === threadId)
    return thread?.members ?? room.members
  }, [room, threadId])

  const memberBots = useMemo(
    () =>
      (room?.members ?? [])
        .map((m) => botById.get(m.botId))
        .filter((b): b is BotSummary => Boolean(b)),
    [botById, room?.members],
  )

  const memberOptions = useMemo<GroupMemberOption[]>(
    () =>
      (room?.members ?? []).map((m) => {
        const b = botById.get(m.botId)
        return {
          botId: m.botId,
          name: b?.name ?? m.botId,
          slug: b?.slug ?? null,
        }
      }),
    [botById, room?.members],
  )

  const {
    liveByConversationId,
    waitingSeats,
    selectedWaitingSeat,
    setSelectedWaitingConversationId,
    interactionSnapshot,
    resolveToolConfirm,
    resolveSessionConsent,
    dismissUserPrompt,
    persistApprovedSandbox,
  } = useBotGroupSeatLive(activeSeats, botById)

  const handleScroll = () => {
    const el = scrollerRef.current
    if (!el) return
    setScrolledFromTop(el.scrollTop > 8)
    const dist = el.scrollHeight - el.scrollTop - el.clientHeight
    stickToBottomRef.current = dist < 72
  }

  useLayoutEffect(() => {
    const el = scrollerRef.current
    if (el && stickToBottomRef.current) {
      el.scrollTop = el.scrollHeight
    }
  }, [messages, liveByConversationId])

  const activeTurnCount = useMemo(() => {
    let count = 0
    for (const m of messages) {
      for (const t of m.turns) {
        if (t.status === 'running' || t.status === 'pending' || t.status === 'waiting_paused') {
          count += 1
        }
      }
    }
    return count
  }, [messages])
  const hasActiveTurns = activeTurnCount > 0

  const activeMention = useMemo(
    () => detectActiveMentionQuery(draft, caretPos),
    [caretPos, draft],
  )

  const mentionCandidates = useMemo(() => {
    if (!activeMention || !room) return []
    const q = activeMention.query.trim().toLowerCase()
    const list: Array<
      | { kind: 'everyone'; key: string; label: string; insertName: string; desc: string }
      | { kind: 'bot'; key: string; bot: BotSummary | undefined; name: string; desc: string }
    > = []
    for (const opt of memberOptions) {
      if (
        !q
        || opt.name.toLowerCase().includes(q)
        || (opt.slug ?? '').toLowerCase().includes(q)
      ) {
        const bot = botById.get(opt.botId)
        list.push({
          kind: 'bot',
          key: opt.botId,
          bot,
          name: opt.name,
          desc: bot?.soulSummary || (opt.slug ? `@${opt.slug}` : ''),
        })
      }
    }
    const everyoneName = zh ? '全体成员' : 'everyone'
    if (
      !q
      || 'everyone'.includes(q)
      || '全体成员'.includes(q)
      || '所有人'.includes(q)
    ) {
      list.push({
        kind: 'everyone',
        key: '__everyone__',
        label: `@${everyoneName}`,
        insertName: everyoneName,
        desc: zh ? '唤醒群内全部成员并行回复' : 'Wake all members in parallel',
      })
    }
    return list
  }, [activeMention, botById, memberOptions, room, zh])

  useEffect(() => {
    setMentionIndex(0)
  }, [activeMention?.query])

  const insertMentionCandidate = (insertName: string) => {
    if (!activeMention) return
    const res = applyMentionInsertion(draft, activeMention, insertName)
    setDraft(res.text)
    setCaretPos(res.caret)
    requestAnimationFrame(() => {
      const el = textareaRef.current
      if (el) {
        el.focus()
        el.setSelectionRange(res.caret, res.caret)
      }
    })
  }

  const handleMentionReply = useCallback((botName: string) => {
    setDraft((prev) => {
      const next = prefixDraftWithMention(prev, botName)
      requestAnimationFrame(() => {
        const el = textareaRef.current
        if (el) {
          el.focus()
          el.setSelectionRange(next.length, next.length)
          setCaretPos(next.length)
        }
      })
      return next
    })
  }, [])

  const openBotHome = useCallback(
    async (bot: BotSummary) => {
      try {
        if (bot.homeConversationId) {
          onSelectConversation(bot.homeConversationId, undefined, { project: null, set: null })
          return
        }
        const { conversation } = await api.botsOpenHomeChat(bot.id)
        onSelectConversation(conversation.id, undefined, { project: null, set: null })
      } catch (err) {
        notifyError(botErrorMessage(err))
      }
    },
    [onSelectConversation],
  )

  const audience = useMemo(
    () =>
      computeGroupDraftAudience(
        draft,
        memberOptions,
        room?.replyMode ?? { kind: 'all' },
      ),
    [draft, memberOptions, room?.replyMode],
  )

  const handleSend = async () => {
    if (!room || sending) return
    const text = draft.trim()
    if (!text) return
    setSending(true)
    const messageId = generateGroupMessageId()
    try {
      const created = await api.botGroupRoomSend({
        groupId: room.id,
        threadId,
        revision: room.revision,
        messageId,
        text,
      })
      setDraft('')
      setCaretPos(0)
      stickToBottomRef.current = true
      setMessages((prev) =>
        prev.some((m) => m.id === created.id) ? prev : [...prev, created],
      )
      void loadLatestPage(true)
    } catch (err) {
      notifyError(botErrorMessage(err))
      void loadLatestPage(true)
    } finally {
      setSending(false)
    }
  }

  const handleTextareaKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (activeMention && mentionCandidates.length > 0) {
      if (e.key === 'ArrowDown') {
        e.preventDefault()
        setMentionIndex((i) => (i + 1) % mentionCandidates.length)
        return
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault()
        setMentionIndex((i) => (i - 1 + mentionCandidates.length) % mentionCandidates.length)
        return
      }
      if (e.key === 'Enter' || e.key === 'Tab') {
        e.preventDefault()
        const picked = mentionCandidates[mentionIndex] ?? mentionCandidates[0]
        if (picked) {
          insertMentionCandidate(
            picked.kind === 'everyone' ? picked.insertName : picked.name,
          )
        }
        return
      }
      if (e.key === 'Escape') {
        e.preventDefault()
        setCaretPos(-1)
        return
      }
    }

    if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
      e.preventDefault()
      void handleSend()
    }
  }

  const handleStop = async (targetBotId?: string | null) => {
    if (!room) return
    try {
      const updated = await api.botGroupRoomStop(room.id, threadId, targetBotId ?? null)
      setPageRoom(updated)
      void loadLatestPage(true)
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  const handleContinueFuse = async (messageId: string) => {
    if (!room || continuingId) return
    setContinuingId(messageId)
    try {
      await api.botGroupRoomContinue(room.id, messageId)
      await loadLatestPage(true)
    } catch (err) {
      notifyError(botErrorMessage(err))
    } finally {
      setContinuingId(null)
    }
  }

  const handleChangeReplyMode = async (nextMode: BotGroupReplyMode) => {
    if (!room) return
    try {
      const updated = await api.botGroupRoomUpdate({
        groupId: room.id,
        revision: room.revision,
        replyMode: nextMode,
      })
      setPageRoom(updated)
      void refreshBotsSnapshot()
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  const handleCreateThread = async () => {
    if (!room) return
    try {
      const res = await api.botGroupThreadCreate(room.id)
      setPageRoom(res.room)
      void refreshBotsSnapshot()
      setHash(botGroupHash(room.id, res.thread.id))
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  const commitRenameThread = async (targetThreadId: string) => {
    if (!room) return
    const nextTitle = threadRenameDraft.trim()
    setRenamingThreadId(null)
    if (!nextTitle) return
    try {
      const updated = await api.botGroupThreadRename(room.id, targetThreadId, nextTitle)
      setPageRoom(updated)
      void refreshBotsSnapshot()
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  const handleDeleteThread = async (targetThreadId: string, title: string) => {
    if (!room) return
    const ok = await confirmDialog({
      message: zh
        ? `删除群子话题「${title}」？该子话题内的群聊记录将被移除，主房间与其他子话题不受影响。`
        : `Delete thread "${title}"? Messages in this thread will be removed while the main room remains intact.`,
      confirmLabel: zh ? '删除话题' : 'Delete thread',
      danger: true,
    })
    if (!ok) return
    try {
      const updated = await api.botGroupThreadDelete(room.id, targetThreadId)
      setPageRoom(updated)
      void refreshBotsSnapshot()
      if (threadId === targetThreadId) {
        setHash(botGroupHash(room.id, null))
      }
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  useEffect(() => {
    if (renamingThreadId) {
      window.setTimeout(() => {
        threadRenameInputRef.current?.focus()
        threadRenameInputRef.current?.select()
      }, 15)
    }
  }, [renamingThreadId])

  if (!room) {
    return (
      <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3.5 px-6 text-center">
        <MessagesSquare size={28} className="text-[var(--text-muted)]" strokeWidth={1.65} />
        <h2 className="text-[17px] font-semibold tracking-tight text-[var(--text)]">
          {zh ? '还没有打开的数字员工群聊' : 'No Bot Group Selected'}
        </h2>
        <p className="max-w-sm text-[13px] leading-relaxed text-[var(--text-muted)]">
          {zh
            ? '将多位数字员工拉入同一群聊房间，用 @名称 点名分工、自动接力协作。'
            : 'Bring multiple Bots into one group chat with @mention routing and automatic handoffs.'}
        </p>
        <Button variant="primary" size="sm" onClick={() => setCreateOpen(true)}>
          <Users size={14} />
          {zh ? '新建数字员工群聊' : 'New Bot Group'}
        </Button>
        <BotGroupModal
          open={createOpen}
          lang={lang}
          onClose={() => setCreateOpen(false)}
          onSaved={(created) => {
            setCreateOpen(false)
            setHash(botGroupHash(created.id))
          }}
        />
      </div>
    )
  }

  const activeThreadObj = threadId
    ? room.threads.find((t) => t.id === threadId) ?? null
    : null
  const canSend = !sending && draft.trim().length > 0
  const stopOwnsSendSlot = hasActiveTurns && !canSend

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      {/* Sleek Single-Line Chat Header */}
      <header
        className={`kv-bot-group-header shrink-0 px-4 ${
          scrolledFromTop ? 'is-scrolled' : ''
        } ${room.threads.length > 0 ? 'has-threads pb-2 pt-2' : 'py-2'}`}
        data-tauri-drag-region={usesNativeTitlebar ? true : undefined}
      >
        <div className="flex min-h-[34px] items-center justify-between gap-3">
          {/* Left: Collapsed Sidebar Actions + Interactive Group Identity Pill */}
          <div className="flex min-w-0 items-center gap-2" data-tauri-drag-region="false">
            {usesNativeTitlebar && sidebarCollapsed && (
              <div
                className={`chat-titlebar-row ${chatTitlebarRowClass} ${chatTitlebarMacInsetClass} -ml-2 mr-1`}
              >
                <ChatTitlebarActions
                  sidebarExpanded={false}
                  onToggleSidebar={onExpandSidebar}
                  onNewConversation={onNewConversation}
                />
              </div>
            )}

            <button
              type="button"
              onClick={() => setManageOpen(true)}
              className="kv-bot-ghost-hover flex min-w-0 items-center gap-2.5 rounded-xl px-2 py-1 text-left"
              title={zh ? '管理群成员与回复设置' : 'Manage group members'}
            >
              <BotGroupAvatarStack members={memberBots} avatarSize={22} maxVisible={4} />
              <h1 className="truncate text-[14.5px] font-semibold tracking-[-0.01em] text-[var(--text)]">
                {room.name}
              </h1>
              <span className="shrink-0 text-[12px] text-[var(--text-muted)]">
                {room.members.length}
              </span>
            </button>
          </div>

          {/* Right: Lightweight Actions */}
          <div className="flex shrink-0 items-center gap-1" data-tauri-drag-region="false">
            {hasActiveTurns && (
              <Button
                variant="ghost"
                size="sm"
                onClick={() => void handleStop(null)}
              >
                <Square size={11.5} />
                {zh ? '全部停止' : 'Stop All'}
              </Button>
            )}
            <IconButton
              size="sm"
              label={zh ? '新话题' : 'New Thread'}
              title={
                zh
                  ? '开辟新子话题（所有成员拥有全新独立上下文）'
                  : 'New sub-thread with fresh member contexts'
              }
              onClick={() => void handleCreateThread()}
            >
              <MessageSquarePlus size={15.5} strokeWidth={1.8} />
            </IconButton>
            <IconButton
              size="sm"
              label={zh ? '成员与设置' : 'Members'}
              title={zh ? '成员与群聊设置' : 'Members & Settings'}
              onClick={() => setManageOpen(true)}
            >
              <Users size={15.5} strokeWidth={1.8} />
            </IconButton>
          </div>
        </div>

        {/* Low-Profile Topic Pill Strip — ONLY shown when sub-threads exist! */}
        {room.threads.length > 0 && (
          <div
            className="custom-scrollbar mt-1 flex items-center gap-1 overflow-x-auto px-1.5 pb-0.5"
            data-tauri-drag-region="false"
          >
            <button
              type="button"
              onClick={() => setHash(botGroupHash(room.id, null))}
              className={`kv-bot-group-thread-pill ${!threadId ? 'is-active' : ''}`}
            >
              <span>{zh ? '主对话' : 'Main'}</span>
            </button>

            {room.threads.map((t) => {
              const active = threadId === t.id
              const label = t.title?.trim() || (zh ? '新话题' : 'Untitled')
              const isRenaming = renamingThreadId === t.id

              if (isRenaming) {
                return (
                  <input
                    key={t.id}
                    ref={threadRenameInputRef}
                    type="text"
                    maxLength={60}
                    value={threadRenameDraft}
                    onChange={(e) => setThreadRenameDraft(e.target.value)}
                    onBlur={() => void commitRenameThread(t.id)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') {
                        e.preventDefault()
                        void commitRenameThread(t.id)
                      } else if (e.key === 'Escape') {
                        e.preventDefault()
                        setRenamingThreadId(null)
                      }
                    }}
                    className="kv-input h-[25px] w-36 rounded-full px-2.5 text-[12px]"
                  />
                )
              }

              return (
                <div
                  key={t.id}
                  className={`kv-bot-group-thread-pill ${active ? 'is-active' : ''}`}
                >
                  <button
                    type="button"
                    onClick={() => setHash(botGroupHash(room.id, t.id))}
                    onDoubleClick={() => {
                      setRenamingThreadId(t.id)
                      setThreadRenameDraft(label)
                    }}
                    className="max-w-[168px] truncate"
                    title={label}
                  >
                    {label}
                  </button>
                  {active && (
                    <span className="ml-0.5 inline-flex items-center gap-0.5">
                      <button
                        type="button"
                        onClick={() => {
                          setRenamingThreadId(t.id)
                          setThreadRenameDraft(label)
                        }}
                        className="rounded-full p-0.5 text-[var(--text-muted)] hover:text-[var(--text)]"
                        title={zh ? '重命名话题' : 'Rename thread'}
                      >
                        <Pencil size={10} />
                      </button>
                      <button
                        type="button"
                        onClick={() => void handleDeleteThread(t.id, label)}
                        className="rounded-full p-0.5 text-[var(--text-muted)] hover:text-danger"
                        title={zh ? '删除话题' : 'Delete thread'}
                      >
                        <X size={10.5} />
                      </button>
                    </span>
                  )}
                </div>
              )
            })}
          </div>
        )}
      </header>

      {/* Pure Conversational Chat Viewport */}
      <div
        ref={scrollerRef}
        onScroll={handleScroll}
        className="custom-scrollbar flex min-h-0 flex-1 flex-col overflow-y-auto px-6 py-4"
      >
        <div className="mx-auto flex w-full max-w-3xl flex-1 flex-col">
          {hasEarlier && (
            <div className="mb-4 flex justify-center">
              <Button
                variant="ghost"
                size="sm"
                disabled={loadingEarlier}
                onClick={() => void loadEarlier()}
              >
                {loadingEarlier
                  ? (zh ? '加载中…' : 'Loading…')
                  : (zh ? '查看更早的聊天记录' : 'Load earlier messages')}
              </Button>
            </div>
          )}

          {loading && messages.length === 0 ? (
            <div className="my-auto flex items-center justify-center py-16 text-[13px] text-[var(--text-muted)]">
              <Loader2 size={16} className="mr-2 animate-spin" />
              {zh ? '正在打开群聊…' : 'Opening group chat…'}
            </div>
          ) : messages.length === 0 ? (
            /* Open, Airy Chat Start Hero (Orca BotGroupStart style — zero boxy card) */
            <div className="my-auto flex flex-col items-center px-4 py-12 text-center">
              <BotGroupAvatarStack members={memberBots} avatarSize={38} maxVisible={6} />
              <h2 className="mt-4 text-[19px] font-semibold tracking-tight text-[var(--text)]">
                {activeThreadObj
                  ? (activeThreadObj.title?.trim() || (zh ? '全新的独立子话题已就绪' : 'New Thread'))
                  : room.name}
              </h2>
              <p className="mt-1.5 max-w-md text-[13px] leading-relaxed text-[var(--text-muted)]">
                {zh
                  ? '直接发话开启讨论，或点击下方 @名称 指定成员。成员之间也可以通过 @点名 自动接力协作。'
                  : 'Start a conversation with this group. Mention specific bots with @Name or @everyone.'}
              </p>
              <div className="mt-5 flex max-w-lg flex-wrap items-center justify-center gap-2">
                {memberOptions.map((m) => {
                  const b = botById.get(m.botId)
                  return (
                    <button
                      key={m.botId}
                      type="button"
                      onClick={() => handleMentionReply(m.name)}
                      className="inline-flex items-center gap-1.5 rounded-full border border-[var(--divider)] bg-[var(--theme-surface)] px-3 py-1.5 text-[12.5px] font-medium text-[var(--text)] shadow-2xs transition-colors hover:bg-[var(--theme-surface-hover)]"
                    >
                      {b && (
                        <BotAvatar
                          avatar={b.avatar}
                          color={b.color}
                          size={16}
                          roundedFull
                        />
                      )}
                      <span>@{m.name}</span>
                    </button>
                  )
                })}
                <button
                  type="button"
                  onClick={() => handleMentionReply(zh ? '全体成员' : 'everyone')}
                  className="inline-flex items-center gap-1.5 rounded-full border border-[var(--divider)] bg-[var(--theme-surface)] px-3 py-1.5 text-[12.5px] font-medium text-[var(--text-muted)] transition-colors hover:bg-[var(--theme-surface-hover)] hover:text-[var(--text)]"
                >
                  <Users size={13.5} />
                  <span>@{zh ? '全体成员' : 'everyone'}</span>
                </button>
              </div>
            </div>
          ) : (
            <div className="flex flex-col gap-3.5 pb-3">
              {messages.map((msg) => {
                const kind = msg.kind
                const quietTurns = msg.turns.filter((t) => {
                  if (t.status !== 'completed' || !t.quiet) return false
                  const rep = t.reply?.trim() ?? ''
                  const ans = t.peerAnswer?.trim() ?? ''
                  return !rep && !ans
                })
                const quietLabel =
                  quietTurns.length > 0
                    ? zh
                      ? `${quietTurns.map((t) => t.botName).join('、')} 已阅 · 无需补充`
                      : `${quietTurns.map((t) => t.botName).join(', ')} read · nothing to add`
                    : null

                return (
                  <Fragment key={msg.id}>
                    {/* 1. User Message Bubble (Kivio Native .chat-user-bubble feel) */}
                    {kind.type === 'owner_post' && (
                      <div className="group/user flex flex-col items-end pt-2">
                        <div className="kv-group-user-bubble">
                          {kind.compact_instructions !== undefined && (
                            <span className="mr-1.5 inline-block rounded bg-[color-mix(in_srgb,var(--text)_8%,transparent)] px-1.5 py-0.5 font-mono text-[11px] text-[var(--text-muted)]">
                              /compact
                            </span>
                          )}
                          {renderUserTextWithMentions(msg.text, memberOptions, botById)}
                        </div>
                        <span className="mt-1 pr-1 text-[11px] tabular-nums text-[var(--text-faint,var(--text-muted))] opacity-0 transition-opacity duration-[var(--kv-dur-fast)] group-hover/user:opacity-100">
                          {formatTime(msg.createdAt)}
                        </span>
                      </div>
                    )}

                    {/* 2. Spine-Aligned Quiet Collaboration Event Lines */}
                    {kind.type === 'mention_handoff' && (
                      <div className="kv-group-event-line">
                        <CornerDownRight size={12} className="shrink-0 opacity-70" />
                        <span>
                          {zh
                            ? `@${kind.from_bot_name} 点名交接给 @${kind.to_bot_name}`
                            : `@${kind.from_bot_name} mentioned @${kind.to_bot_name}`}
                        </span>
                      </div>
                    )}

                    {kind.type === 'peer_ask' && (
                      <div className="kv-group-event-line">
                        <CornerDownRight size={12} className="shrink-0 opacity-70" />
                        <span>
                          {zh
                            ? `@${kind.from_bot_name} 向 @${kind.to_bot_name} 发起群内协同请求`
                            : `@${kind.from_bot_name} asked @${kind.to_bot_name}`}
                          {kind.subject ? ` · ${kind.subject}` : ''}
                        </span>
                      </div>
                    )}

                    {kind.type === 'peer_reply_wake' && (
                      <div className="kv-group-event-line">
                        <CornerDownRight size={12} className="shrink-0 opacity-70" />
                        <span>
                          {zh
                            ? `@${kind.from_bot_name} 已将协同结果回传给 @${kind.to_bot_name}`
                            : `@${kind.from_bot_name} replied to @${kind.to_bot_name}`}
                        </span>
                      </div>
                    )}

                    {/* 3. Compact Inline 6-Hop Safety Fuse Banner (collapses to quiet line once resumed) */}
                    {kind.type === 'auto_hop_paused' &&
                      (kind.resumed ? (
                        <div className="kv-group-event-line">
                          <RotateCw size={11.5} className="shrink-0 opacity-70" />
                          <span>
                            {zh
                              ? `已确认继续协作（连续 ${kind.hop_count} 跳后恢复）`
                              : `Continued collaboration after ${kind.hop_count} automatic handoffs`}
                          </span>
                        </div>
                      ) : (
                        <div className="kv-group-fuse-banner my-1 ml-10">
                          <div className="min-w-0 flex-1">
                            <div className="text-[13px] font-medium text-[var(--text)]">
                              {zh
                                ? `自动协作接力已连续执行 ${kind.hop_count} 跳，已暂停唤醒 ${kind.paused_bot_names.map((n) => `@${n}`).join('、')}`
                                : `Paused after ${kind.hop_count} automatic handoffs (${kind.paused_bot_names.map((n) => `@${n}`).join(', ')})`}
                            </div>
                            <div className="mt-0.5 text-[11.5px] text-[var(--text-muted)]">
                              {zh
                                ? '为避免无限往返消耗额度，请确认是否继续接力。'
                                : 'Confirm to continue another round of collaboration.'}
                            </div>
                          </div>
                          <Button
                            variant="primary"
                            size="sm"
                            disabled={continuingId === msg.id}
                            onClick={() => void handleContinueFuse(msg.id)}
                          >
                            <Play size={12} />
                            {continuingId === msg.id
                              ? (zh ? '唤醒中…' : 'Resuming…')
                              : (zh ? '继续协作' : 'Continue')}
                          </Button>
                        </div>
                      ))}

                    {/* 4. Borderless Conversational Bot Replies */}
                    {msg.turns.map((turn) => (
                      <BotGroupTurnRow
                        key={turn.operationId}
                        turn={turn}
                        bot={botById.get(turn.botId)}
                        live={
                          turn.status === 'running'
                            ? liveByConversationId.get(turn.conversationId)
                            : undefined
                        }
                        zh={zh}
                        onStopTurn={(bId) => void handleStop(bId)}
                        onMentionReply={handleMentionReply}
                        onOpenBotHome={(b) => void openBotHome(b)}
                      />
                    ))}

                    {/* 5. Coalesced Quiet NO_REPLY Whisper */}
                    {quietLabel && (
                      <div className="pl-10 text-[11.5px] text-[var(--text-faint,var(--text-muted))]">
                        {quietLabel}
                      </div>
                    )}
                  </Fragment>
                )
              })}
            </div>
          )}
        </div>
      </div>

      {/* Inline Multi-Bot Approval / AskUser Dock */}
      {waitingSeats.length > 0 && selectedWaitingSeat && (
        <div className="shrink-0 pt-1">
          <div className="mx-auto flex w-full max-w-3xl items-center gap-2 px-6 pb-1">
            <span className="text-[11.5px] font-medium text-[var(--text-muted)]">
              {zh ? '等待你的确认：' : 'Awaiting your input:'}
            </span>
            <div className="flex flex-wrap items-center gap-1">
              {waitingSeats.map((ws) => {
                const b = botById.get(ws.botId)
                const active = ws.conversationId === selectedWaitingSeat.conversationId
                return (
                  <button
                    key={ws.conversationId}
                    type="button"
                    onClick={() => setSelectedWaitingConversationId(ws.conversationId)}
                    className={`inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-[11.5px] font-medium transition-colors ${
                      active
                        ? 'border-[var(--accent)] bg-[color-mix(in_srgb,var(--accent)_10%,var(--theme-surface))] text-[var(--text)]'
                        : 'border-[var(--divider)] bg-[var(--theme-surface)] text-[var(--text-muted)] hover:text-[var(--text)]'
                    }`}
                  >
                    {b && <BotAvatar avatar={b.avatar} color={b.color} size={14} roundedFull />}
                    <span>{ws.botName}</span>
                  </button>
                )
              })}
            </div>
          </div>
          <PendingInteractionSlot
            snapshot={interactionSnapshot}
            activeAgentRuntime={selectedWaitingSeat.runtime}
            onResolveToolConfirm={resolveToolConfirm}
            onResolveSessionConsent={resolveSessionConsent}
            onDismissUserPrompt={dismissUserPrompt}
            onPersistApprovedSandbox={persistApprovedSandbox}
          />
        </div>
      )}

      {/* Floating Kivio-Native Chat Composer (.chat-composer-shell) */}
      <div className="shrink-0 px-6 pb-4 pt-1">
        <div className="relative mx-auto w-full max-w-3xl">
          {/* @Mention Autocomplete Menu */}
          {activeMention && mentionCandidates.length > 0 && (
            <div
              className="kv-menu chat-motion-popover custom-scrollbar absolute bottom-full left-2 z-40 mb-2 max-h-60 w-68 overflow-y-auto"
              role="listbox"
            >
              {mentionCandidates.map((cand, idx) => {
                const selected = idx === mentionIndex
                return (
                  <button
                    key={cand.key}
                    type="button"
                    role="option"
                    aria-selected={selected}
                    onMouseDown={(e) => {
                      e.preventDefault()
                      insertMentionCandidate(
                        cand.kind === 'everyone' ? cand.insertName : cand.name,
                      )
                    }}
                    className={`kv-menu-item flex w-full items-center gap-2.5 text-left ${
                      selected
                        ? 'bg-[color-mix(in_srgb,var(--text)_7%,transparent)]'
                        : ''
                    }`}
                  >
                    {cand.kind === 'everyone' ? (
                      <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-full bg-[color-mix(in_srgb,var(--text)_8%,transparent)] text-[var(--text-muted)]">
                        <Users size={12} />
                      </span>
                    ) : cand.bot ? (
                      <BotAvatar
                        avatar={cand.bot.avatar}
                        color={cand.bot.color}
                        size={20}
                        roundedFull
                      />
                    ) : null}
                    <div className="min-w-0 flex-1">
                      <div className="truncate text-[12.5px] font-medium text-[var(--text)]">
                        {cand.kind === 'everyone' ? cand.label : `@${cand.name}`}
                      </div>
                      {cand.desc && (
                        <div className="truncate text-[11px] text-[var(--text-muted)]">
                          {cand.desc}
                        </div>
                      )}
                    </div>
                  </button>
                )
              })}
            </div>
          )}

          <div className="chat-composer-shell kv-group-composer-card relative rounded-2xl border px-3.5 pb-2.5 pt-3.5 transition-[box-shadow,border-color] duration-[var(--kv-dur-normal)] ease-[var(--kv-ease-out)]">
            <textarea
              ref={textareaRef}
              rows={1}
              value={draft}
              onChange={(e) => {
                setDraft(e.target.value)
                setCaretPos(e.target.selectionStart ?? e.target.value.length)
              }}
              onClick={(e) =>
                setCaretPos(e.currentTarget.selectionStart ?? draft.length)
              }
              onKeyUp={(e) =>
                setCaretPos(e.currentTarget.selectionStart ?? draft.length)
              }
              onKeyDown={handleTextareaKeyDown}
              placeholder={
                zh
                  ? `在「${room.name}」发消息，输入 @ 点名成员…`
                  : `Message ${room.name}, @ to mention a bot…`
              }
              className="kv-group-composer-textarea custom-scrollbar"
            />

            {/* Bottom Toolbar inside Composer Card */}
            <div className="flex items-center justify-between gap-2 pt-1">
              <div className="flex min-w-0 items-center gap-1">
                <IconButton
                  size="sm"
                  shape="circle"
                  label={zh ? '插入 @ 点名' : 'Mention member'}
                  onClick={() => {
                    const el = textareaRef.current
                    const pos = el?.selectionStart ?? draft.length
                    const needSpace = pos > 0 && !/\s/.test(draft[pos - 1])
                    const ins = needSpace ? ' @' : '@'
                    const next = `${draft.slice(0, pos)}${ins}${draft.slice(pos)}`
                    const nextCaret = pos + ins.length
                    setDraft(next)
                    setCaretPos(nextCaret)
                    requestAnimationFrame(() => {
                      if (el) {
                        el.focus()
                        el.setSelectionRange(nextCaret, nextCaret)
                      }
                    })
                  }}
                >
                  <AtSign size={15.5} strokeWidth={1.8} />
                </IconButton>

                <GroupReplyModePicker
                  replyMode={room.replyMode}
                  audience={audience}
                  members={memberOptions}
                  botById={botById}
                  zh={zh}
                  onSelectMode={(mode) => void handleChangeReplyMode(mode)}
                />
              </div>

              {/* Circular Send / Stop Crossfade Slot (matching Kivio InputBar) */}
              <div className="chat-composer-send-slot relative h-8 w-8 shrink-0">
                <button
                  type="button"
                  onClick={() => void handleSend()}
                  disabled={!canSend}
                  tabIndex={stopOwnsSendSlot ? -1 : undefined}
                  aria-hidden={stopOwnsSendSlot}
                  aria-label={zh ? '发送' : 'Send'}
                  title={zh ? '发送 (Enter)' : 'Send (Enter)'}
                  className={`chat-composer-send absolute inset-0 flex items-center justify-center rounded-full transition-[opacity,transform,background-color,color] duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-standard)] ${
                    stopOwnsSendSlot
                      ? 'pointer-events-none scale-90 opacity-0'
                      : 'opacity-100'
                  } ${canSend ? 'is-ready' : ''}`}
                >
                  <ArrowUp size={15} strokeWidth={2} />
                </button>
                <button
                  type="button"
                  onClick={() => void handleStop(null)}
                  tabIndex={stopOwnsSendSlot ? undefined : -1}
                  aria-hidden={!stopOwnsSendSlot}
                  aria-label={zh ? '停止生成' : 'Stop generating'}
                  title={zh ? '停止全部群成员当前回合' : 'Stop all running turns'}
                  className={`absolute inset-0 flex items-center justify-center rounded-full bg-[var(--text)] text-[var(--theme-surface)] transition-[opacity,transform] duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-standard)] hover:opacity-85 ${
                    stopOwnsSendSlot
                      ? 'opacity-100'
                      : 'pointer-events-none scale-90 opacity-0'
                  }`}
                >
                  <Square size={11.5} strokeWidth={2.4} fill="currentColor" />
                </button>
              </div>
            </div>
          </div>
        </div>
      </div>

      <BotGroupModal
        open={manageOpen}
        room={room}
        lang={lang}
        onClose={() => setManageOpen(false)}
        onSaved={(updated) => {
          setPageRoom(updated)
          setManageOpen(false)
          void loadLatestPage(true)
        }}
        onDeleted={() => {
          setManageOpen(false)
          onNewConversation()
        }}
      />
    </div>
  )
}
