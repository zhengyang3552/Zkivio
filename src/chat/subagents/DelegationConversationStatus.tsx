import { useContext } from 'react'
import { MessageCircleQuestion, Users } from 'lucide-react'
import type { ParsedDelegatedTaskCompletion } from '../../api/botContracts'
import { AgentIcon } from '../../components/AgentIcon'
import { Button } from '../../components/Button'
import { useLang, type Lang } from '../../components/i18n'
import { openPeerThreadViewer, parsePeerDelegatedThreadId } from '../devices/peerThreadViewerStore'
import { asSubagentMember, delegationStatusLabel, DelegationProjectionContext, isDelegationPending, OpenDelegatedConversation, useDelegationProjection } from './delegation'
import { SharedSubagentGroup, type SharedSubagentMember } from './SharedSubagentGroup'
import { TimelineDivider } from '../TimelineDivider'

type DelegationStatusProps = {
  conversationId: string | null
  lang: Lang
}

function fallbackStatusState(status: string | undefined): SharedSubagentMember['state'] {
  if (status === 'completed' || status === 'failed') return status
  if (status === 'cancelled' || status === 'interrupted') return 'cancelled'
  return 'unknown'
}

function fallbackStatusLabel(status: string | undefined, zh: boolean): string {
  switch (status) {
    case 'completed': return zh ? '已完成' : 'Completed'
    case 'failed': return zh ? '失败' : 'Failed'
    case 'cancelled': return zh ? '已取消' : 'Cancelled'
    case 'interrupted': return zh ? '已中断' : 'Interrupted'
    default: return zh ? '委派任务已结束' : 'Delegated task ended'
  }
}

export function DelegationCompletion({
  taskId,
  taskIds,
  fallbackTasks,
  timestamp,
}: {
  taskId: string
  taskIds?: readonly string[]
  fallbackTasks?: readonly ParsedDelegatedTaskCompletion[]
  timestamp: number
}) {
  const zh = useLang() === 'zh'
  const children = useContext(DelegationProjectionContext).children
  const open = useContext(OpenDelegatedConversation)
  const fallback = zh ? '委派任务已结束' : 'Delegated task ended'
  const ids = taskIds && taskIds.length > 0 ? taskIds : (taskId ? [taskId] : [])
  const fallbackById = new Map((fallbackTasks ?? []).map(item => [item.taskId, item]))
  const members: SharedSubagentMember[] = []
  for (const id of ids) {
    const child = children.find(item => item.taskId === id)
    if (child) {
      const original = child.originalTurn
        ? { ...child, ...child.originalTurn, activity: null, waitingForInput: false }
        : child
      const member = asSubagentMember(original, open)
      const pending = isDelegationPending(original.status)
      const label = pending ? fallback : delegationStatusLabel(original.status, false, false)
      const summary = `${child.title} · ${label}`
      members.push({
        ...member,
        state: pending ? 'unknown' : member.state,
        statusLabel: label,
        reportedAt: timestamp * 1000,
        openLabel: zh ? `打开子对话 · ${summary}` : `Open child conversation · ${summary}`,
      })
      continue
    }
    const parsed = fallbackById.get(id)
    if (parsed && (ids.length > 1 || parsed.title || parsed.threadId)) {
      const name = parsed.title || (zh ? '委派任务' : 'Delegated task')
      const label = fallbackStatusLabel(parsed.status, zh)
      const summary = `${name} · ${label}`
      members.push({
        id,
        name,
        state: fallbackStatusState(parsed.status),
        statusLabel: label,
        reportedAt: timestamp * 1000,
        onOpen: parsed.threadId && open ? () => open(parsed.threadId!) : undefined,
        openLabel: parsed.threadId
          ? (zh ? `打开子对话 · ${summary}` : `Open child conversation · ${summary}`)
          : undefined,
      })
    }
  }
  if (!members.length) {
    return <div className="kv-subagent-line text-[var(--text-muted)]">
      <Users size={14} aria-hidden="true" />
      {ids.length > 1
        ? (zh ? `委派任务已结束 · ${ids.length} 项` : `Delegated tasks ended · ${ids.length}`)
        : fallback}
    </div>
  }
  return <SharedSubagentGroup members={members} />
}

export function DelegationOrigin({ conversationId, lang, onOpenConversation }: DelegationStatusProps & {
  onOpenConversation?: (id: string) => void
}) {
  const { parent } = useDelegationProjection(conversationId)
  if (!parent) return null
  const zh = lang === 'zh'
  const name = parent.agentName
  const label = name ? (zh ? `由 ${name} 委派` : `Delegated by ${name}`) : (zh ? '委派自对话' : 'Delegated from')
  const title = parent.title || (zh ? '父对话' : 'Parent conversation')
  const openLabel = zh ? `打开父对话 ${title}` : `Open parent conversation ${title}`
  return <div className="chat-content-inset shrink-0 px-6 pt-2 [container-type:inline-size]">
    <TimelineDivider label={label} title={title}
      action={onOpenConversation && { label: openLabel, open: () => onOpenConversation(parent.threadId) }}>
      <span className="inline-flex min-w-0 max-w-[min(85cqi,32rem)] items-center gap-1.5">
        {parent.agentId && <AgentIcon id={parent.agentId} size={14} className="shrink-0" />}
        <span className="truncate">{label} · {title}</span>
      </span>
    </TimelineDivider>
  </div>
}

export function DelegationPendingQuestionsBanner({ conversationId, lang, onOpenConversation }: DelegationStatusProps & {
  onOpenConversation?: (id: string) => void
}) {
  const { children } = useDelegationProjection(conversationId)
  const waiting = children.filter(child => child.waitingForInput && isDelegationPending(child.status))
  if (!waiting.length) return null
  const zh = lang === 'zh'
  return <div className="chat-content-inset shrink-0 px-6 pb-2" role="status" aria-live="polite">
    <div className="mx-auto flex w-full max-w-4xl flex-col gap-1.5">
      {waiting.map(child => {
        const title = child.title || (zh ? '子对话' : 'Delegated task')
        const peerTarget = child.threadId.startsWith('peer:') ? parsePeerDelegatedThreadId(child.threadId) : null
        const handleOpen = peerTarget
          ? () => openPeerThreadViewer({ ...peerTarget, title })
          : onOpenConversation
            ? () => onOpenConversation(child.threadId)
            : undefined
        return <div
          key={child.taskId}
          className="flex items-center gap-2 rounded-lg border border-[var(--border-subtle)] bg-[var(--surface-elevated)] px-3 py-1.5 text-xs"
        >
          <MessageCircleQuestion size={14} className="shrink-0 text-[var(--accent)]" aria-hidden="true" />
          {child.runtime && <AgentIcon id={child.runtime} size={14} className="shrink-0" />}
          <span className="min-w-0 flex-1 truncate">
            <span className="font-medium text-[var(--text-primary)]">{title}</span>
            <span className="ml-1.5 text-[var(--text-muted)]">
              {zh ? '正在等待你的回答' : 'Waiting for your input'}
            </span>
          </span>
          {handleOpen && <Button size="sm" variant="primary" onClick={handleOpen}>
            {zh ? '前往回答' : 'Answer'}
          </Button>}
        </div>
      })}
    </div>
  </div>
}
