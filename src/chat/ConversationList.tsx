import { Fragment, memo, useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import {
  Archive,
  Check,
  ChevronRight,
  Clock,
  GitBranch,
  GitFork,
  GitMerge,
  GitPullRequest,
  GitPullRequestClosed,
  GitPullRequestDraft,
  Layers,
  Moon,
  Pin,
} from 'lucide-react'
import { useSidebarDisclosure, type DeviceThread } from './devices/useSidebarDevices'
import type { DeviceDirectory } from './devices/DeviceWorkbenchData'
import { DeviceThreadLink, SidebarDeviceGlyph, type NavigateDevice } from './devices/SidebarDevices'
import { scopedEntityKey } from '../environment-runtime/public/index'
import { buildForkGroups, type ForkConversationGroup } from './forkTree'
import type { ChatProject, ChatSet, ConversationListItem } from './types'
import { i18n, type I18n, type Lang } from '../components/i18n'
import { AgentIcon } from '../components/AgentIcon'
import { chatApi, normalizeAgentRuntime } from './api'
import {
  displayConversationTitle,
  FORK_TITLE_SUFFIX,
  isPlaceholderTitle,
  isProvisionalTitle,
} from './conversationTitle'
import { SwapTitle } from './SwapTitle'
import {
  ConversationContextMenu,
  type ConversationMenuAnchor,
} from './ConversationContextMenu'
import { formatRelativeTime } from './sessionLibrary/format'
import { useGitBadge } from './dock/useGitBadge'
import {
  findCachedPullRequestForBranch,
  getPullRequestCacheVersion,
  subscribePullRequestCache,
  warmPullRequests,
} from './dock/pullRequestCache'
import { ProjectIcon } from './ProjectIcon'
import type { ConversationRunMark } from './hooks/useConversationRunMarks'
import type { ConversationWaitKind } from './runInteractionInbox'
import type { PullRequestItem, PullRequestState } from '../api/dockContracts'

const PR_STATE_GLYPH: Record<PullRequestState, { icon: typeof GitPullRequest; className: string }> = {
  open: { icon: GitPullRequest, className: 'text-success' },
  draft: { icon: GitPullRequestDraft, className: 'text-neutral-400 dark:text-neutral-500' },
  merged: { icon: GitMerge, className: 'text-violet-600 dark:text-violet-400' },
  closed: { icon: GitPullRequestClosed, className: 'text-danger' },
}

const EXTERNAL_AGENT_LABELS: Record<string, string> = {
  claude: 'Claude Code',
  codex: 'Codex',
  opencode: 'OpenCode',
  gemini: 'Gemini CLI',
  kimi: 'Kimi CLI',
  pi: 'Pi',
  hermes: 'Hermes',
  grok: 'Grok',
  dsh: 'dsh',
  antigravity: 'Antigravity',
}

function externalAgentDisplayName(agentId: string): string {
  return EXTERNAL_AGENT_LABELS[agentId] ?? agentId
}

function prStateLabel(state: PullRequestState, t: I18n): string {
  return {
    open: t.prStateOpen,
    draft: t.prStateDraft,
    merged: t.prStateMerged,
    closed: t.prStateClosed,
  }[state]
}

export type SidebarWaitKind = ConversationWaitKind | 'delegation'

function waitingKindLabel(kind: SidebarWaitKind, t: I18n): string {
  if (kind === 'delegation') return t.chatWaitingSubtasks
  return kind === 'approval'
    ? t.chatWaitingApproval
    : kind === 'consent'
      ? t.chatWaitingConsent
      : t.chatWaitingInput
}

function ProjectBranch({ workdir }: { workdir: string }) {
  const { state } = useGitBadge(workdir)
  if (state?.status !== 'ready' || !state.head) return null
  return (
    <span className="ml-auto flex min-w-0 max-w-[45%] items-center gap-1" title={state.head}>
      <GitBranch size={11} className="shrink-0" aria-hidden="true" />
      <span className="min-w-0 truncate text-left" dir="rtl"><bdi dir="ltr">{state.head}</bdi></span>
    </span>
  )
}

/** 对话所属分组标签：优先「集 · 名」，否则项目名（按 project_id，退回 folder===项目名）。
 *  与 Sidebar 搜索弹层的显示逻辑一致。无归属时返回空串。 */
function conversationFolderLabel(
  conv: ConversationListItem,
  projects: ChatProject[],
  sets: ChatSet[],
  t: I18n,
): string {
  const setId = conv.set_id ?? conv.setId ?? null
  if (setId) {
    const setName = sets.find((s) => s.id === setId)?.name
    if (setName) return `${t.chatSetPrefix} · ${setName}`
  }
  const projectId = conv.project_id ?? conv.projectId ?? null
  const project = projectId
    ? projects.find((p) => p.id === projectId)
    : projects.find((p) => conv.folder === p.name)
  return project?.name ?? conv.folder ?? ''
}

/** 归档退场：比 `--kv-dur-fast`（150ms）略长，给 transitionend 漏触发时兜底卸行。 */
const ARCHIVE_EXIT_MS = 240
/** 单条主对话展开时默认展示的分支上限，超出后提供「展开全部」。 */
const FORK_CHILD_PREVIEW_LIMIT = 5

function setTitleScrollDuration(event: React.AnimationEvent<HTMLSpanElement>) {
  if (event.animationName !== 'kv-conv-title-scroll' || !(event.target instanceof HTMLElement)) return
  const viewport = event.currentTarget
  const overflow = event.target.scrollWidth - viewport.clientWidth
  // 动画开始时再测量，此时行尾按钮已经展开，标题也已打完。
  viewport.style.setProperty('--kv-title-scroll-duration', `${Math.max(1, overflow / 36)}s`)
}

function conversationUsesExternalAgent(conv: ConversationListItem): boolean {
  const runtime = normalizeAgentRuntime(conv)
  return runtime.kind === 'external' && Boolean(runtime.externalAgentId)
}

type ExitingRow = {
  item: ConversationListItem
  index: number
  /** 父列表已经摘掉过这一行；若之后又出现，视为归档失败，取消退场。 */
  detached: boolean
}

interface ConversationListProps {
  activeDevice?: Pick<DeviceDirectory, 'environmentId' | 'label' | 'online'>
  deviceThreads?: readonly DeviceThread[]
  onNavigateDevice?: NavigateDevice
  conversations: ConversationListItem[]
  currentConversationId?: string
  generatingConversationIds?: ReadonlySet<string>
  waitingConversations?: ReadonlyMap<string, SidebarWaitKind>
  titleGeneratingConversationIds?: ReadonlySet<string>
  conversationRunMarks?: ReadonlyMap<string, ConversationRunMark>
  scheduledTaskNamesByConversation?: ReadonlyMap<string, string[]>
  projects: ChatProject[]
  sets: ChatSet[]
  lang: Lang
  compact?: boolean
  /** Flat sidebar: title first, with optional ownership below. */
  cardLayout?: boolean
  showAssistantName?: boolean
  // 「最近」平铺列表用：在每条对话右侧显示其所属「集 / 项目」标签（与搜索弹层一致）。
  // 项目/集 tab 的嵌套列表不传（已在该分组下，标签冗余）。
  showFolderLabel?: boolean
  /** 「最近」平铺列表用：置顶对话（调用方已排在最前）归入「置顶」小标题下，与其余对话用分隔线隔开。 */
  groupPinned?: boolean
  /** 将同一列表内同源分叉对话折到主对话下缩进显示；Bot 子话题内关闭以免二次缩进。 */
  groupForks?: boolean
  /**
   * 集/项目下的手动排序。**不传 = 不可拖**（「最近」就不传：那里的语义是时间线）。
   * `scopeId` 写进容器的 `data-reorder-scope`，让 useInsertionReorder 只在本分组内取样。
   */
  reorder?: {
    scopeId: string
    draggingId: string | null
    startDrag: (e: React.PointerEvent<HTMLElement>, id: string) => void
  }
  onSelectConversation: (id: string, conversation?: ConversationListItem) => void
  onRenameConversation: (id: string, title: string) => Promise<void>
  onRegenerateConversationTitle: (id: string) => Promise<void>
  onTogglePinConversation: (id: string, pinned: boolean) => Promise<void>
  /** 一键归档（侧栏默认不再显示归档对话） */
  onArchiveConversation: (id: string) => Promise<void>
  onExportConversation: (id: string, title: string) => Promise<void>
  onDeleteConversation: (id: string) => Promise<void>
  onMoveConversationToProject: (id: string, projectId: string | undefined) => Promise<void>
  onMoveConversationToSet: (id: string, setId: string | undefined) => Promise<void>
  onOpenInPopout?: (id: string) => void | Promise<void>
}

const EMPTY_STRING_SET: ReadonlySet<string> = new Set()

interface ConversationRowProps {
  conv: ConversationListItem
  nested: boolean
  rowCardLayout: boolean
  rowCompact: boolean
  rowActive: boolean
  activeDevice?: Pick<DeviceDirectory, 'environmentId' | 'label' | 'online'>
  ownGenerating: boolean
  isGenerating: boolean
  waitingKind?: SidebarWaitKind
  runMark?: ConversationRunMark
  isTitleGenerating: boolean
  isRenaming: boolean
  renameDraft: string
  renameInputRef: React.RefObject<HTMLInputElement>
  isExiting: boolean
  isDragging: boolean
  folderLabel: string
  setId?: string | null
  ownerSetColor?: string | null
  project?: ChatProject
  prItem: PullRequestItem | null
  scheduledTasksTitle: string
  groupPinned: boolean
  showAssistantName: boolean
  lang: Lang
  snoozed: boolean
  forkCount: number
  forksExpanded: boolean
  canDrag: boolean
  onStartDrag?: (e: React.PointerEvent<HTMLElement>, id: string) => void
  onSelectConversation: (id: string, conversation?: ConversationListItem) => void
  onTogglePinConversation: (id: string, pinned: boolean) => Promise<void>
  onOpenMenu: (conversationId: string, clientX: number, clientY: number) => void
  onStartRename: (conv: ConversationListItem) => void
  onRenameDraftChange: (value: string) => void
  onCommitRename: (conversationId: string) => Promise<void>
  onCancelRename: () => void
  onBeginArchive: (conv: ConversationListItem) => void
  onFinishExit: (id: string) => void
  onToggleForkExpanded: (parentId: string) => void
}

const ConversationRow = memo(function ConversationRow({
  conv,
  nested,
  rowCardLayout,
  rowCompact,
  rowActive,
  activeDevice,
  ownGenerating,
  isGenerating,
  waitingKind,
  runMark,
  isTitleGenerating,
  isRenaming,
  renameDraft,
  renameInputRef,
  isExiting,
  isDragging,
  folderLabel,
  setId,
  ownerSetColor,
  project,
  prItem,
  scheduledTasksTitle,
  groupPinned,
  showAssistantName,
  lang,
  snoozed,
  forkCount,
  forksExpanded,
  canDrag,
  onStartDrag,
  onSelectConversation,
  onTogglePinConversation,
  onOpenMenu,
  onStartRename,
  onRenameDraftChange,
  onCommitRename,
  onCancelRename,
  onBeginArchive,
  onFinishExit,
  onToggleForkExpanded,
}: ConversationRowProps) {
  const t = i18n[lang]
  const waitLabel = waitingKind ? waitingKindLabel(waitingKind, t) : undefined
  const isWaiting = Boolean(waitingKind)
  const snoozedUntil = conv.triage?.snoozed_until
  const triageLabel = snoozed && snoozedUntil
    ? (lang === 'zh' ? '稍后处理' : 'Snoozed until') + ' ' + new Date(snoozedUntil).toLocaleString(lang)
    : conv.triage?.settled ? (lang === 'zh' ? '已处理' : 'Settled') : ''
  const runMarkLabel = runMark === 'unread' ? t.chatReplyUnread
    : runMark === 'failed' ? t.chatReplyFailed
      : undefined
  const folderGlyph = rowCardLayout && folderLabel
    ? setId
      ? <Layers size={14} className="shrink-0" style={ownerSetColor ? { color: ownerSetColor } : undefined} aria-hidden="true" />
      : <ProjectIcon workdir={project ? project.root_path ?? project.rootPath : undefined} color={project?.color} name={project?.name ?? folderLabel} />
    : null
  const projectWorkdir = project ? project.root_path ?? project.rootPath : undefined
  const worktreeBranch = conv.worktree?.branch?.trim() || ''
  const prTooltip = prItem
    ? `PR #${prItem.number} · ${prStateLabel(prItem.state, t)}${prItem.checks === 'failure' ? ` · ${t.prChecksFailure}` : ''}`
    : ''
  const runtime = normalizeAgentRuntime(conv)
  const externalAgentId = runtime.kind === 'external' ? runtime.externalAgentId || null : null
  const externalAgentLabel = externalAgentId ? externalAgentDisplayName(externalAgentId) : ''
  // 左槽优先级：PR 状态 > 定时任务 > 普通运行点；PR 与定时同时存在时，定时时钟顺移至右槽。
  const leadUsesPr = Boolean(prItem)
  const leadUsesClock = !leadUsesPr && Boolean(scheduledTasksTitle)
  const clockSpilledToTrailing = leadUsesPr && Boolean(scheduledTasksTitle)
  // 分支对话：把「（分支）」后缀从可截断的标题里拆出，改成轻量图标，避免与 Git 分支混淆。
  const isFork = Boolean(conv.forked_from ?? conv.forkedFrom)
  const listedTitle = displayConversationTitle(conv.title, conv.preview)
  const displayTitle =
    isFork && listedTitle.endsWith(FORK_TITLE_SUFFIX)
      ? listedTitle.slice(0, -FORK_TITLE_SUFFIX.length)
      : listedTitle
  const visibleTitle = displayTitle || t.chatLibUntitled
  const updatedAt = conv.updated_at ?? 0
  // 行内不放时间与归属文字，统一收进悬停提示；悬停/聚焦时才算，不必为了「x 分钟前」定时重绘整列表。
  // 列表只显示标题第一行，提示里给完整标题。
  const fullTitle = !isPlaceholderTitle(conv.title) && conv.title?.includes('\n')
    ? conv.title.trim()
    : visibleTitle
  const describeRow = () => [
    isGenerating || isTitleGenerating
      ? t.chatTitleGenerating.replace('{title}', fullTitle)
      : fullTitle,
    waitLabel,
    externalAgentLabel,
    !rowCardLayout && !nested ? activeDevice?.label : undefined,
    !rowCardLayout ? folderLabel : '',
    worktreeBranch ? `${t.chatWorktreeBranch}${worktreeBranch}` : '',
    prTooltip,
    runMarkLabel,
    triageLabel,
    scheduledTasksTitle,
    formatRelativeTime(updatedAt, t),
  ].filter(Boolean).join('\n')
  const showRowTooltip = (e: React.SyntheticEvent<HTMLElement>) => {
    e.currentTarget.title = describeRow()
  }

  if (isRenaming) {
    return (
      <div
        className={`kv-conv-exit${isExiting ? ' is-exiting' : ''}`}
        aria-hidden={isExiting || undefined}
      >
        <div
          data-reorder-id={!nested ? conv.id : undefined}
          className={`kv-conv-row group relative flex min-w-0 items-center rounded-lg ${
            isDragging ? 'is-dragging ' : ''
          }${rowActive ? 'is-active' : ''}`}
        >
          <input
            ref={renameInputRef}
            type="text"
            value={renameDraft}
            onChange={(e) => onRenameDraftChange(e.target.value)}
            onBlur={() => void onCommitRename(conv.id)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault()
                void onCommitRename(conv.id)
              }
              if (e.key === 'Escape') {
                onCancelRename()
              }
            }}
            className={`min-w-0 flex-1 border-0 bg-transparent text-left outline-none focus:ring-0 ${
              rowCardLayout
                ? 'h-[58px] pl-[26px] pr-2 pb-[30px] pt-2 text-[13px] leading-5'
                : rowCompact
                ? 'h-8 pl-[26px] pr-1.5 text-[13px] leading-5'
                : 'pl-[26px] pr-2.5 py-2 text-[13px]'
            } text-neutral-900`}
            placeholder={t.chatLibUntitled}
          />
          {rowCardLayout && activeDevice && <SidebarDeviceGlyph host={activeDevice} className="mr-2 mt-2 self-start" />}
        </div>
      </div>
    )
  }

  const leadStatusLabel = isWaiting
    ? waitLabel
    : isGenerating
      ? t.chatGenerating
      : undefined
  const prMeta = prItem ? PR_STATE_GLYPH[prItem.state] : null
  const PrIcon = prMeta?.icon
  // 外框固定 18×18，内图标始终取偶数像素（10 / 14），保证与 SVG 圆环严格同心不偏半像素。
  const leadIconSize = isWaiting || isGenerating ? 10 : 14
  const leadCornerTone = isWaiting
    ? 'waiting'
    : runMark === 'unread'
      ? 'unread'
      : runMark === 'failed'
        ? 'failed'
        : leadUsesPr && prItem?.state === 'open' && prItem.checks === 'failure'
          ? 'ci-fail'
          : undefined

  return (
    <div
      className={`kv-conv-exit${isExiting ? ' is-exiting' : ''}`}
      aria-hidden={isExiting || undefined}
      onTransitionEnd={(event) => {
        if (event.target !== event.currentTarget) return
        if (
          event.propertyName !== 'grid-template-rows'
          && event.propertyName !== 'opacity'
        ) return
        onFinishExit(conv.id)
      }}
    >
      <div
        data-reorder-id={!nested ? conv.id : undefined}
        data-nested-fork={nested ? '' : undefined}
        onPointerDown={!nested && canDrag && onStartDrag ? (e) => onStartDrag(e, conv.id) : undefined}
        onContextMenu={(e) => {
          e.preventDefault()
          e.stopPropagation()
          onOpenMenu(conv.id, e.clientX, e.clientY)
        }}
        className={`kv-conv-row group relative flex min-w-0 items-center rounded-lg ${
          isDragging ? 'is-dragging ' : ''
        }${rowActive ? 'is-active' : ''}`}
      >
      <span className={`pointer-events-none absolute left-1.5 flex h-5 w-[18px] items-center justify-center ${rowCardLayout ? 'top-2' : 'top-1/2 -translate-y-1/2'}`}>
        {leadUsesPr || leadUsesClock ? (
          <span
            className="kv-lead-icon"
            data-running={isGenerating ? '' : undefined}
            data-waiting={isWaiting ? '' : undefined}
            aria-label={leadStatusLabel ?? (leadUsesPr ? prTooltip : scheduledTasksTitle)}
            role={isWaiting || isGenerating ? 'status' : 'img'}
          >
            {isWaiting && (
              <svg className="kv-lead-wait-ring" viewBox="0 0 18 18" aria-hidden="true">
                <circle cx="9" cy="9" r="8" fill="none" stroke="currentColor" strokeWidth="1.5" strokeDasharray="3.2 2.4" strokeLinecap="round" />
              </svg>
            )}
            {isGenerating && (
              <svg className="kv-lead-orbit-ring" viewBox="0 0 18 18" aria-hidden="true">
                <circle className="kv-lead-orbit-track" cx="9" cy="9" r="8" fill="none" stroke="currentColor" strokeWidth="1.5" />
                <circle cx="9" cy="9" r="8" fill="none" stroke="currentColor" strokeWidth="1.5" strokeDasharray="16 35" strokeLinecap="round" />
              </svg>
            )}
            {leadUsesPr && PrIcon && prMeta ? (
              <PrIcon size={leadIconSize} strokeWidth={2.1} className={`kv-lead-glyph ${prMeta.className}`} aria-hidden="true" />
            ) : (
              <Clock size={leadIconSize} strokeWidth={1.95} className="kv-lead-glyph text-neutral-400 dark:text-neutral-500" aria-hidden="true" />
            )}
            {leadCornerTone && (
              <span className={`kv-lead-corner-dot is-${leadCornerTone}`} aria-hidden="true" />
            )}
          </span>
        ) : (
          <span
            className="kv-run-mark"
            data-running={isGenerating ? '' : undefined}
            data-waiting={isWaiting ? '' : undefined}
            data-mark={runMark}
            aria-hidden={!(isGenerating || isWaiting) || undefined}
            aria-label={leadStatusLabel}
            role={isGenerating || isWaiting ? 'status' : undefined}
          >
            {/* 点阵只在运行时挂载：空闲行不多出 9 个节点，挂载即触发绽开动画 */}
            {isGenerating && (
              <span className="kv-run-mark-ring" aria-hidden="true">
                <i /><i /><i /><i /><i /><i /><i /><i /><i />
              </span>
            )}
            {isWaiting && (
              <span className="kv-wait-mark" aria-hidden="true">
                <span className="kv-wait-halo" />
                <span className="kv-wait-core" />
              </span>
            )}
          </span>
        )}
      </span>
      <button
        type="button"
        aria-label={rowCardLayout ? visibleTitle : undefined}
        aria-description={[waitLabel ?? runMarkLabel, !rowCardLayout && !nested && activeDevice?.label].filter(Boolean).join(' · ') || undefined}
        onClick={() => onSelectConversation(conv.id, conv)}
        onDoubleClick={(e) => {
          e.preventDefault()
          e.stopPropagation()
          onStartRename(conv)
        }}
        className={`kv-conv-title min-w-0 flex-1 text-left outline-none transition-colors ${
          rowCardLayout
            ? 'pl-[26px] pr-2 py-2 text-[13px] leading-5'
            : rowCompact
            ? 'h-8 pl-[26px] pr-1 text-[13px] leading-5'
            : 'pl-[26px] pr-2 py-2 text-[13px]'
        }`}
        onMouseEnter={showRowTooltip}
        onFocus={showRowTooltip}
      >
        <span className="flex min-w-0 items-center gap-1">
          {/* 边缘渐隐替代省略号；模型标题替换时打字机逐字打出，悬停平滑滚动看全文。 */}
          <span
            className="kv-conv-title-window min-w-0 flex-1 overflow-hidden"
            onAnimationStart={setTitleScrollDuration}
          >
            <SwapTitle
              text={visibleTitle}
              className={`kv-conv-title-text block w-max whitespace-nowrap pr-2.5${
                isTitleGenerating
                || (ownGenerating && isProvisionalTitle(displayTitle, conv.preview))
                  ? ' kv-title-provisional'
                  : ''
              }`}
            />
          </span>
          {isFork && !nested && (
            <span
              className="flex shrink-0 text-neutral-400 dark:text-neutral-500"
              title={t.chatForkedFromOther}
            >
              <GitFork size={12} strokeWidth={1.9} aria-hidden="true" />
            </span>
          )}
        </span>
        {rowCardLayout && (
          <span className={`mt-0.5 flex h-5 min-w-0 items-center gap-1.5 text-[11px] font-normal text-neutral-500 ${waitLabel ? 'pr-20' : clockSpilledToTrailing || externalAgentId ? 'pr-16' : 'pr-12'}`}>
            {folderLabel && <>
              {folderGlyph}
              <span className="min-w-0 flex-1 truncate" title={folderLabel}>
                {folderLabel}
              </span>
            </>}
            {worktreeBranch ? (
              <span className="ml-auto flex min-w-0 max-w-[50%] items-center gap-1" title={worktreeBranch}>
                <GitBranch size={11} className="shrink-0" aria-hidden="true" />
                <span className="min-w-0 truncate text-left" dir="rtl"><bdi dir="ltr">{worktreeBranch}</bdi></span>
              </span>
            ) : (
              projectWorkdir && <ProjectBranch workdir={projectWorkdir} />
            )}
            {prItem && prMeta && (
              <span className={`shrink-0 font-medium ${prMeta.className}`} title={prTooltip}>
                #{prItem.number}
              </span>
            )}
          </span>
        )}
        {showAssistantName && !nested && (conv.assistant_name ?? conv.assistantName) && (
          <span className="mt-0.5 block truncate text-[11px] font-normal text-neutral-400 dark:text-neutral-500">
            {(conv.assistant_name ?? conv.assistantName)}
          </span>
        )}
      </button>
      {/* 操作区在展开按钮左侧伸缩，避免悬停或键盘聚焦时挤走点击目标。 */}
      <div
        className={`kv-conv-trailing ${rowCardLayout ? activeDevice ? 'absolute right-8 bottom-[7px]' : 'absolute right-1 bottom-[7px]' : 'relative mr-1'} flex h-[22px] shrink-0 items-center justify-end`}
        data-pinned={conv.pinned ? '' : undefined}
      >
        <span className={`kv-conv-meta pointer-events-none flex items-center gap-1.5 pr-0.5 ${rowCardLayout ? 'text-neutral-500' : 'text-neutral-400 dark:text-neutral-500'}`}>
          {waitLabel && (
            <span className="kv-conv-wait-pill">{waitLabel}</span>
          )}
          {!rowCardLayout && worktreeBranch && (
            <span className="flex shrink-0" aria-label={`${t.chatWorktreeBranch}${worktreeBranch}`}>
              <GitBranch size={12} strokeWidth={2} aria-hidden="true" />
            </span>
          )}
          {conv.pinned && !groupPinned && <Pin size={12} strokeWidth={2} className="shrink-0" aria-hidden="true" />}
          {triageLabel && (snoozed
            ? <Moon size={12} aria-label={triageLabel} />
            : <Check size={12} aria-label={triageLabel} />)}
          {clockSpilledToTrailing && (
            <Clock size={12} strokeWidth={1.85} className="shrink-0" aria-label={scheduledTasksTitle} />
          )}
          {externalAgentId && (
            <span className="kv-conv-cli-icon flex shrink-0" aria-label={externalAgentLabel}>
              <AgentIcon id={externalAgentId} size={14} />
            </span>
          )}
        </span>
        <div className="kv-conv-actions absolute inset-y-0 right-0 flex items-center gap-0.5">
          <button
            type="button"
            data-no-drag
            onClick={(e) => {
              e.stopPropagation()
              void onTogglePinConversation(conv.id, !conv.pinned)
            }}
            className={`shrink-0 rounded-md p-0.5 hover:bg-neutral-900/[0.06] ${
              conv.pinned ? 'text-neutral-700' : 'text-neutral-400 hover:text-neutral-700'
            }`}
            aria-label={conv.pinned ? t.chatUnpin : t.chatPin}
            title={conv.pinned ? t.chatUnpin : t.chatPin}
          >
            <Pin size={14} strokeWidth={conv.pinned ? 2.5 : 1.75} />
          </button>
          <button
            type="button"
            data-no-drag
            onClick={(e) => {
              e.stopPropagation()
              onBeginArchive(conv)
            }}
            className="shrink-0 rounded-md p-0.5 text-neutral-400 hover:bg-neutral-900/[0.06] hover:text-neutral-700"
            aria-label={t.chatLibArchive}
            title={t.chatLibArchive}
          >
            <Archive size={14} strokeWidth={1.75} />
          </button>
        </div>
      </div>
      {!nested && forkCount > 0 && (
        <button
          type="button"
          data-no-drag
          onClick={(e) => {
            e.stopPropagation()
            onToggleForkExpanded(conv.id)
          }}
          aria-label={forksExpanded ? t.chatCollapseBranches : t.chatExpandBranches}
          aria-expanded={forksExpanded}
          title={t.chatBranchCount.replace('{count}', String(forkCount))}
          className={`mr-0.5 flex h-5 shrink-0 items-center gap-0.5 rounded px-1 text-[11px] font-medium tabular-nums text-neutral-400 transition-colors hover:bg-neutral-900/[0.06] hover:text-neutral-700 dark:text-neutral-500 dark:hover:text-neutral-200 ${
            rowCardLayout ? 'mt-2 self-start' : ''
          }`}
        >
          {!forksExpanded && <span>{forkCount}</span>}
          <ChevronRight
            size={12}
            strokeWidth={2}
            className={`transition-transform duration-[var(--kv-dur-fast)] ${
              forksExpanded ? 'rotate-90' : ''
            }`}
          />
        </button>
      )}
      {/* Keep the device outside the hover actions so it never gives up its column. */}
      {rowCardLayout && activeDevice && <SidebarDeviceGlyph host={activeDevice} className="mr-2 mt-2 self-start" />}
      </div>
    </div>
  )
})

export const ConversationList = memo(function ConversationList({
  activeDevice,
  deviceThreads,
  onNavigateDevice,
  conversations,
  currentConversationId,
  generatingConversationIds = EMPTY_STRING_SET,
  waitingConversations,
  titleGeneratingConversationIds = EMPTY_STRING_SET,
  conversationRunMarks,
  scheduledTaskNamesByConversation,
  projects,
  sets,
  lang,
  compact = false,
  cardLayout = false,
  showAssistantName = true,
  showFolderLabel = false,
  groupPinned = false,
  groupForks = true,
  reorder,
  onSelectConversation,
  onRenameConversation,
  onRegenerateConversationTitle,
  onTogglePinConversation,
  onArchiveConversation,
  onExportConversation,
  onDeleteConversation,
  onMoveConversationToProject,
  onMoveConversationToSet,
  onOpenInPopout,
}: ConversationListProps) {
  const [menuState, setMenuState] = useState<{
    conversationId: string
    anchor: ConversationMenuAnchor
  } | null>(null)
  const [menuNativeSessionId, setMenuNativeSessionId] = useState<string | null>(null)
  const [menuNativeSessionLoading, setMenuNativeSessionLoading] = useState(false)
  const t = i18n[lang]
  const [renamingId, setRenamingId] = useState<string | null>(null)
  const [renameDraft, setRenameDraft] = useState('')
  const renameInputRef = useRef<HTMLInputElement>(null)
  const exitingRef = useRef<Map<string, ExitingRow>>(new Map())
  const exitTimersRef = useRef<Map<string, number>>(new Map())
  const [exitingIds, setExitingIds] = useState<ReadonlySet<string>>(() => new Set())
  const activeOwnerId = activeDevice?.environmentId ?? ''
  const [ownerScope, setOwnerScope] = useState(activeOwnerId)
  if (ownerScope !== activeOwnerId) {
    setOwnerScope(activeOwnerId)
    setMenuState(null)
    setRenamingId(null)
    setExitingIds((prev) => (prev.size === 0 ? prev : new Set()))
  }
  useEffect(() => {
    for (const timer of exitTimersRef.current.values()) window.clearTimeout(timer)
    exitTimersRef.current.clear()
    exitingRef.current.clear()
  }, [activeOwnerId])
  const [snoozeClock, setSnoozeClock] = useState(Date.now)
  // 订阅共享 PR 缓存；侧栏不按行发起 gh 轮询，仅对有独立 worktree 的唯一仓库后台低频预热。
  useSyncExternalStore(
    subscribePullRequestCache,
    getPullRequestCacheVersion,
    getPullRequestCacheVersion,
  )
  const warmWorkdirsKey = useMemo(() => {
    const dirs = new Set<string>()
    for (const item of conversations) {
      const wtPath = item.worktree?.path?.trim()
      if (wtPath && item.worktree?.branch?.trim()) {
        const projectId = item.project_id ?? item.projectId
        const project = projects.find((p) => (projectId ? p.id === projectId : p.name === item.folder))
        dirs.add((project?.root_path ?? project?.rootPath)?.trim() || wtPath)
      }
    }
    return [...dirs].sort().join('\n')
  }, [conversations, projects])
  useEffect(() => {
    if (!warmWorkdirsKey) return
    for (const dir of warmWorkdirsKey.split('\n')) warmPullRequests(dir)
  }, [warmWorkdirsKey])

  useEffect(() => {
    const now = Date.now()
    let next = Infinity
    for (const item of conversations) {
      const until = item.triage?.snoozed_until
      if (until && until > now) next = Math.min(next, until)
    }
    if (next < Infinity) {
      const timer = window.setTimeout(() => setSnoozeClock(Date.now()), Math.min(next - now, 2_147_483_647))
      return () => window.clearTimeout(timer)
    }
  }, [conversations, snoozeClock])

  const finishExit = useCallback((id: string) => {
    const timer = exitTimersRef.current.get(id)
    if (timer !== undefined) {
      window.clearTimeout(timer)
      exitTimersRef.current.delete(id)
    }
    exitingRef.current.delete(id)
    setExitingIds((prev) => {
      if (!prev.has(id)) return prev
      const next = new Set(prev)
      next.delete(id)
      return next
    })
  }, [])

  const displayedConversations = useMemo(() => {
    if (exitingIds.size === 0) return conversations
    const present = new Set(conversations.map((item) => item.id))
    const extras = [...exitingRef.current.values()]
      .filter((row) => !present.has(row.item.id))
      .sort((a, b) => a.index - b.index)
    if (extras.length === 0) return conversations
    const list = [...conversations]
    for (const row of extras) {
      list.splice(Math.min(row.index, list.length), 0, row.item)
    }
    return list
  }, [conversations, exitingIds])

  const menuConversation = menuState
    ? displayedConversations.find((c) => c.id === menuState.conversationId)
    : undefined
  const menuUsesExternalAgent = Boolean(
    menuConversation && conversationUsesExternalAgent(menuConversation),
  )

  const menuConversationId = menuConversation?.id ?? null

  useEffect(() => {
    if (!menuConversationId || !menuUsesExternalAgent) {
      setMenuNativeSessionId(null)
      setMenuNativeSessionLoading(false)
      return
    }
    const conversationId = menuConversationId
    let cancelled = false
    setMenuNativeSessionLoading(true)
    setMenuNativeSessionId(null)
    void chatApi
      .getExternalNativeSessionId(conversationId)
      .then((id) => {
        if (!cancelled) setMenuNativeSessionId(id)
      })
      .catch(() => {
        if (!cancelled) setMenuNativeSessionId(null)
      })
      .finally(() => {
        if (!cancelled) setMenuNativeSessionLoading(false)
      })
    return () => {
      cancelled = true
    }
  }, [menuConversationId, menuUsesExternalAgent])

  useEffect(() => {
    if (exitingIds.size === 0) return
    const present = new Set(conversations.map((item) => item.id))
    for (const id of exitingIds) {
      const row = exitingRef.current.get(id)
      if (!row) continue
      if (!present.has(id)) {
        row.detached = true
        continue
      }
      if (row.detached) finishExit(id)
    }
  }, [conversations, exitingIds, finishExit])

  useEffect(() => {
    const timers = exitTimersRef.current
    return () => {
      for (const timer of timers.values()) window.clearTimeout(timer)
    }
  }, [])

  useEffect(() => {
    if (renamingId) {
      renameInputRef.current?.focus()
      renameInputRef.current?.select()
    }
  }, [renamingId])

  const conversationsRef = useRef(conversations)
  conversationsRef.current = conversations
  const displayedConversationsRef = useRef(displayedConversations)
  displayedConversationsRef.current = displayedConversations
  const renameDraftRef = useRef(renameDraft)
  renameDraftRef.current = renameDraft

  /** 右键在光标处弹出菜单（不再用行尾 ⋯ / 图钉按钮）。 */
  const openMenuAtPointer = useCallback((conversationId: string, clientX: number, clientY: number) => {
    setMenuState({
      conversationId,
      anchor: { left: clientX, top: clientY },
    })
  }, [])

  const startRename = useCallback((conv: ConversationListItem) => {
    setRenamingId(conv.id)
    setRenameDraft(displayConversationTitle(conv.title, conv.preview))
    setMenuState(null)
  }, [])

  const cancelRename = useCallback(() => {
    setRenamingId(null)
  }, [])

  const commitRename = useCallback(async (conversationId: string) => {
    const nextTitle = renameDraftRef.current.trim()
    setRenamingId(null)
    if (!nextTitle || isPlaceholderTitle(nextTitle)) return
    const conv = conversationsRef.current.find((c) => c.id === conversationId)
    if (!conv || conv.title === nextTitle) return
    // 未改动即不提交：列表显示的是整理过的标题（占位回落、去 Markdown），不能因为失焦就把它写回。
    if (nextTitle === displayConversationTitle(conv.title, conv.preview)) return
    await onRenameConversation(conversationId, nextTitle)
  }, [onRenameConversation])

  const beginArchive = useCallback((conv: ConversationListItem) => {
    const index = displayedConversationsRef.current.indexOf(conv)
    if (!exitingRef.current.has(conv.id)) {
      exitingRef.current.set(conv.id, { item: conv, index: Math.max(0, index), detached: false })
      setExitingIds((prev) => {
        const next = new Set(prev)
        next.add(conv.id)
        return next
      })
      exitTimersRef.current.set(
        conv.id,
        window.setTimeout(() => finishExit(conv.id), ARCHIVE_EXIT_MS),
      )
    }
    void onArchiveConversation(conv.id)
  }, [finishExit, onArchiveConversation])

  const [expandedForkParents, setExpandedForkParents] = useSidebarDisclosure('forkParents')
  const [showAllForkParents, setShowAllForkParents] = useSidebarDisclosure('allForkParents')

  const forkGroups = useMemo<ForkConversationGroup[]>(() => {
    if (!groupForks) {
      return displayedConversations.map((conv) => ({
        root: conv,
        children: [],
        effectiveUpdatedAt: conv.updated_at ?? 0,
      }))
    }
    return buildForkGroups(displayedConversations)
  }, [displayedConversations, groupForks])

  const activeNestedParent = useMemo(() => {
    if (!currentConversationId) return null
    for (const group of forkGroups) {
      const childIndex = group.children.findIndex((child) => child.id === currentConversationId)
      if (childIndex >= 0) {
        return { parentId: group.root.id, exceedsPreview: childIndex >= FORK_CHILD_PREVIEW_LIMIT }
      }
    }
    return null
  }, [currentConversationId, forkGroups])

  const lastAutoExpandedChildRef = useRef<string | null>(null)
  useEffect(() => {
    if (!currentConversationId || !activeNestedParent) {
      lastAutoExpandedChildRef.current = null
      return
    }
    if (lastAutoExpandedChildRef.current === currentConversationId) return
    lastAutoExpandedChildRef.current = currentConversationId
    setExpandedForkParents((prev) => {
      if (prev.has(activeNestedParent.parentId)) return prev
      const next = new Set(prev)
      next.add(activeNestedParent.parentId)
      return next
    })
    if (activeNestedParent.exceedsPreview) {
      setShowAllForkParents((prev) => {
        if (prev.has(activeNestedParent.parentId)) return prev
        const next = new Set(prev)
        next.add(activeNestedParent.parentId)
        return next
      })
    }
  }, [activeNestedParent, currentConversationId, setExpandedForkParents, setShowAllForkParents])

  const toggleForkExpanded = useCallback((parentId: string) => {
    setExpandedForkParents((prev) => {
      const next = new Set(prev)
      if (next.has(parentId)) next.delete(parentId)
      else next.add(parentId)
      return next
    })
  }, [setExpandedForkParents])

  const toggleShowAllForks = useCallback((parentId: string) => {
    setShowAllForkParents((prev) => {
      const next = new Set(prev)
      if (next.has(parentId)) next.delete(parentId)
      else next.add(parentId)
      return next
    })
  }, [setShowAllForkParents])

  const timeline = useMemo(() => {
    type TimelineItem =
      | { kind: 'group'; key: string; group: ForkConversationGroup; pinned: boolean; updatedAt: number }
      | { kind: 'device'; key: string; thread: DeviceThread; pinned: boolean; updatedAt: number }
    const groups: TimelineItem[] = forkGroups.map((group) => ({
      kind: 'group',
      key: activeOwnerId ? scopedEntityKey(activeOwnerId, group.root.id) : group.root.id,
      group,
      pinned: Boolean(group.root.pinned),
      updatedAt: group.effectiveUpdatedAt,
    }))
    if (!deviceThreads?.length) return groups
    const devices: TimelineItem[] = deviceThreads.map((thread) => ({
      kind: 'device',
      key: thread.key,
      thread,
      pinned: Boolean(thread.pinned),
      updatedAt: thread.updated_at,
    }))
    return [...groups, ...devices].sort(
      (a, b) => Number(b.pinned) - Number(a.pinned)
        || b.updatedAt - a.updatedAt
        || a.key.localeCompare(b.key),
    )
  }, [activeOwnerId, forkGroups, deviceThreads])

  if (timeline.length === 0) {
    return null
  }

  const renderConversationRow = (
    conv: ConversationListItem,
    options: {
      nested: boolean
      forkChildren?: readonly ConversationListItem[]
      forksExpanded?: boolean
    },
  ) => {
    const forkChildren = options.forkChildren ?? []
    const forksExpanded = Boolean(options.forksExpanded)
    const rowCardLayout = cardLayout && !options.nested
    const rowCompact = options.nested ? true : compact
    const active = currentConversationId === conv.id

    // 折叠态把子分支的等待/生成/未读/失败状态透传到父行，避免活跃分支藏在折叠项里被漏看。
    let collapsedWaiting: SidebarWaitKind | undefined
    let collapsedGenerating = false
    let collapsedRunMark: ConversationRunMark | undefined
    let collapsedHasActiveChild = false
    if (!options.nested && forkChildren.length > 0 && !forksExpanded) {
      for (const child of forkChildren) {
        if (child.id === currentConversationId) collapsedHasActiveChild = true
        const childWait = waitingConversations?.get(child.id)
        if (childWait && !collapsedWaiting) collapsedWaiting = childWait
        if (!childWait && generatingConversationIds.has(child.id)) collapsedGenerating = true
        const childMark = childWait || generatingConversationIds.has(child.id)
          ? undefined
          : conversationRunMarks?.get(child.id) ?? (child.triage?.unread && currentConversationId !== child.id ? 'unread' : undefined)
        if (childMark === 'failed') collapsedRunMark = 'failed'
        else if (childMark === 'unread' && !collapsedRunMark) collapsedRunMark = 'unread'
      }
    }

    const ownWaitingKind = waitingConversations?.get(conv.id)
    const waitingKind = ownWaitingKind ?? collapsedWaiting
    const isWaiting = Boolean(waitingKind)
    const ownGenerating = !ownWaitingKind && generatingConversationIds.has(conv.id)
    const isGenerating = !isWaiting && (ownGenerating || collapsedGenerating)
    const ownRunMark = ownWaitingKind || ownGenerating
      ? undefined
      : conversationRunMarks?.get(conv.id) ?? (conv.triage?.unread && !active ? 'unread' : undefined)
    const runMark = isWaiting || isGenerating ? undefined : ownRunMark ?? collapsedRunMark
    const rowActive = active || collapsedHasActiveChild
    const snoozedUntil = conv.triage?.snoozed_until
    const snoozed = Boolean(snoozedUntil && snoozedUntil > snoozeClock)
    const isTitleGenerating = titleGeneratingConversationIds.has(conv.id)
    const isRenaming = renamingId === conv.id
    const isExiting = exitingIds.has(conv.id)
    const folderLabel = (showFolderLabel || rowCardLayout) && !options.nested
      ? conversationFolderLabel(conv, projects, sets, t)
      : ''
    const setId = conv.set_id ?? conv.setId
    const ownerSet = setId ? sets.find(item => item.id === setId) : undefined
    const projectId = conv.project_id ?? conv.projectId
    const project = !setId
      ? projects.find(item => projectId ? item.id === projectId : Boolean(conv.folder && item.name === conv.folder))
      : undefined
    const projectWorkdir = project ? project.root_path ?? project.rootPath : undefined
    const worktreeBranch = conv.worktree?.branch?.trim() || ''
    const prItem: PullRequestItem | null = worktreeBranch
      ? findCachedPullRequestForBranch([conv.worktree?.path, projectWorkdir], worktreeBranch)
      : null
    const scheduledTaskNames = scheduledTaskNamesByConversation?.get(conv.id)
    const scheduledTasksTitle = scheduledTaskNames
      ? t.chatConversationScheduledTasks + scheduledTaskNames.join(lang === 'zh' ? '、' : ', ')
      : ''
    const isDragging = !options.nested && reorder?.draggingId === conv.id

    return (
      <ConversationRow
        conv={conv}
        nested={options.nested}
        rowCardLayout={rowCardLayout}
        rowCompact={rowCompact}
        rowActive={rowActive}
        activeDevice={activeDevice}
        ownGenerating={ownGenerating}
        isGenerating={isGenerating}
        waitingKind={waitingKind}
        runMark={runMark}
        isTitleGenerating={isTitleGenerating}
        isRenaming={isRenaming}
        renameDraft={isRenaming ? renameDraft : ''}
        renameInputRef={renameInputRef}
        isExiting={isExiting}
        isDragging={isDragging}
        folderLabel={folderLabel}
        setId={setId}
        ownerSetColor={ownerSet?.color}
        project={project}
        prItem={prItem}
        scheduledTasksTitle={scheduledTasksTitle}
        groupPinned={groupPinned}
        showAssistantName={showAssistantName}
        lang={lang}
        snoozed={snoozed}
        forkCount={forkChildren.length}
        forksExpanded={forksExpanded}
        canDrag={Boolean(reorder)}
        onStartDrag={reorder?.startDrag}
        onSelectConversation={onSelectConversation}
        onTogglePinConversation={onTogglePinConversation}
        onOpenMenu={openMenuAtPointer}
        onStartRename={startRename}
        onRenameDraftChange={setRenameDraft}
        onCommitRename={commitRename}
        onCancelRename={cancelRename}
        onBeginArchive={beginArchive}
        onFinishExit={finishExit}
        onToggleForkExpanded={toggleForkExpanded}
      />
    )
  }

  return (
    <>
      <div
        className={cardLayout ? 'space-y-0.5 py-0.5' : compact ? 'py-0.5' : 'space-y-0.5 py-1'}
        data-reorder-scope={reorder?.scopeId}
      >
        {timeline.map((entry, index) => {
          const pinnedHeader = groupPinned && entry.pinned && index === 0
          const pinnedDivider = groupPinned && !entry.pinned && index > 0
            && Boolean(timeline[index - 1]?.pinned)

          const groupMarker = pinnedHeader
            ? <div className="px-2 pb-0.5 pt-1 text-[11px] font-medium text-neutral-400 dark:text-neutral-500">{t.chatPinnedGroup}</div>
            : pinnedDivider
              ? <div className="mx-2 my-1.5 h-px bg-neutral-900/[0.06]" role="separator" />
              : null

          if (entry.kind === 'device') {
            return onNavigateDevice ? (
              <Fragment key={entry.key}>
                {groupMarker}
                <DeviceThreadLink
                  row={entry.thread}
                  navigate={onNavigateDevice}
                  lang={lang}
                  cardLayout={cardLayout}
                  active={Boolean(
                    currentConversationId
                    && activeOwnerId
                    && entry.thread.host.environmentId === activeOwnerId
                    && entry.thread.id === currentConversationId,
                  )}
                />
              </Fragment>
            ) : null
          }

          const { root: conv, children } = entry.group
          const forksExpanded = children.length > 0 && expandedForkParents.has(conv.id)
          const showAllChildren = showAllForkParents.has(conv.id)
          const visibleChildren = showAllChildren ? children : children.slice(0, FORK_CHILD_PREVIEW_LIMIT)

          return (
            <Fragment key={entry.key}>
              {groupMarker}
              <div
                data-reorder-conv={reorder ? '' : undefined}
                data-reorder-id={reorder ? conv.id : undefined}
                className="min-w-0"
              >
                {renderConversationRow(conv, {
                  nested: false,
                  forkChildren: children,
                  forksExpanded,
                })}
                {children.length > 0 && (
                  <div className={`kv-fork-collapse${forksExpanded ? ' is-open' : ''}`}>
                    <div className="kv-fork-collapse-clip">
                      <div className="kv-fork-collapse-body ml-[15px] mt-0.5 space-y-0.5 border-l border-[color-mix(in_srgb,var(--text)_10%,transparent)] pl-1.5">
                        {visibleChildren.map((child) => (
                          <Fragment key={child.id}>
                            {renderConversationRow(child, { nested: true })}
                          </Fragment>
                        ))}
                        {children.length > FORK_CHILD_PREVIEW_LIMIT && (
                          <button
                            type="button"
                            data-no-drag
                            onClick={() => toggleShowAllForks(conv.id)}
                            className="ml-2 mt-0.5 rounded-md px-1.5 py-0.5 text-left text-[11.5px] font-medium text-neutral-400 transition-colors hover:bg-[var(--theme-surface-hover)] hover:text-neutral-600 dark:text-neutral-500 dark:hover:text-neutral-300"
                          >
                            {showAllChildren
                              ? t.chatShowLessBranches
                              : t.chatShowAllBranches.replace('{count}', String(children.length))}
                          </button>
                        )}
                      </div>
                    </div>
                  </div>
                )}
              </div>
            </Fragment>
          )
        })}
      </div>

      {menuState && menuConversation && (
        <ConversationContextMenu
          anchor={menuState.anchor}
          conversationFolder={menuConversation.folder}
          conversationProjectId={menuConversation.project_id ?? menuConversation.projectId ?? null}
          conversationSetId={menuConversation.set_id ?? menuConversation.setId ?? null}
          isBotConversation={Boolean(menuConversation.bot_id ?? menuConversation.botId)}
          projects={projects}
          sets={sets}
          lang={lang}
          canRegenerateTitle={(menuConversation.message_count ?? 0) > 0}
          regeneratingTitle={titleGeneratingConversationIds.has(menuConversation.id)}
          showNativeSession={menuUsesExternalAgent}
          nativeSessionId={menuNativeSessionId}
          nativeSessionLoading={menuNativeSessionLoading}
          onRegenerateTitle={() => void onRegenerateConversationTitle(menuConversation.id)}
          onExport={() => void onExportConversation(
            menuConversation.id,
            displayConversationTitle(menuConversation.title, menuConversation.preview)
              || t.chatLibUntitled,
          )}
          onMoveToProject={(projectId) => void onMoveConversationToProject(menuConversation.id, projectId)}
          onMoveToSet={(setId) => void onMoveConversationToSet(menuConversation.id, setId)}
          onOpenInPopout={onOpenInPopout ? () => void onOpenInPopout(menuConversation.id) : undefined}
          onDelete={() => void onDeleteConversation(menuConversation.id)}
          onClose={() => setMenuState(null)}
        />
      )}
    </>
  )
})
