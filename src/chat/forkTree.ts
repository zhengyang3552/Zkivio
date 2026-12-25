import type { ConversationListItem } from './types'
import { orderGroupConversations, partitionPinnedFirst, type ConversationPin } from './conversationPins'

export interface ForkConversationGroup {
  root: ConversationListItem
  children: ConversationListItem[]
  /** 根对话与子分支中最新的更新时间，用于时间线排序时让活跃分支带动主对话上浮。 */
  effectiveUpdatedAt: number
}

/** 读取对话的直接分叉来源对话 ID（兼容 snake_case 与 camelCase）。 */
export function forkParentId(conv: Pick<ConversationListItem, 'forked_from' | 'forkedFrom'>): string | null {
  const origin = conv.forked_from ?? conv.forkedFrom
  const id = (origin?.conversation_id ?? origin?.conversationId)?.trim()
  return id || null
}

/**
 * 将同一作用域内的分叉对话按根主对话压平收纳为单层组：
 * - 多级分叉（A → B → C）统一压平挂在当前作用域可见的最高祖先 A 下，避免侧栏多层缩进挤压宽度；
 * - 若祖先不在当前作用域（已删除、已归档、跨项目移动或被筛选隐藏），分叉自动退回顶层展示，不产生孤儿；
 * - 若子分支被显式置顶而祖先未置顶，子分支保留在顶层，避免置顶项藏进未置顶的折叠行中；
 * - 子分支按置顶优先、更新时间倒序排列。
 */
export function buildForkGroups(conversations: readonly ConversationListItem[]): ForkConversationGroup[] {
  if (conversations.length === 0) return []
  const byId = new Map<string, ConversationListItem>()
  for (const conv of conversations) {
    byId.set(conv.id, conv)
  }

  const resolveVisibleRoot = (conv: ConversationListItem): ConversationListItem | null => {
    let cursor = forkParentId(conv)
    if (!cursor || cursor === conv.id || !byId.has(cursor)) return null
    const visited = new Set<string>([conv.id])
    let ancestor: ConversationListItem | null = null
    while (cursor && !visited.has(cursor)) {
      const candidate = byId.get(cursor)
      if (!candidate) break
      visited.add(cursor)
      ancestor = candidate
      const nextCursor = forkParentId(candidate)
      if (nextCursor && visited.has(nextCursor)) {
        // 遇到异常循环引用时不再折叠，回退到顶层避免整组从列表消失。
        return null
      }
      const nextCandidate = nextCursor ? byId.get(nextCursor) : undefined
      // 若当前祖先已置顶而更高层祖先未置顶，当前祖先会停留在顶层，不再越过它向上归并。
      if (candidate.pinned && nextCandidate && !nextCandidate.pinned) break
      cursor = nextCursor
    }
    if (!ancestor) return null
    // 置顶的分支若主对话未置顶，保留在顶层，避免被藏进未置顶折叠项。
    if (conv.pinned && !ancestor.pinned) return null
    return ancestor
  }

  const childrenByRoot = new Map<string, ConversationListItem[]>()
  const nestedIds = new Set<string>()
  for (const conv of conversations) {
    const root = resolveVisibleRoot(conv)
    if (!root) continue
    nestedIds.add(conv.id)
    const bucket = childrenByRoot.get(root.id)
    if (bucket) bucket.push(conv)
    else childrenByRoot.set(root.id, [conv])
  }

  const groups: ForkConversationGroup[] = []
  for (const conv of conversations) {
    if (nestedIds.has(conv.id)) continue
    const children = childrenByRoot.get(conv.id) ?? []
    if (children.length > 1) {
      children.sort((a, b) => Number(Boolean(b.pinned)) - Number(Boolean(a.pinned)) || (b.updated_at ?? 0) - (a.updated_at ?? 0))
    }
    let effectiveUpdatedAt = conv.updated_at ?? 0
    for (const child of children) {
      if ((child.updated_at ?? 0) > effectiveUpdatedAt) {
        effectiveUpdatedAt = child.updated_at ?? 0
      }
    }
    groups.push({ root: conv, children, effectiveUpdatedAt })
  }
  return groups
}

/**
 * 项目 / 集分组排序：先按分叉关系收拢，再以「根对话 + 家族最新活跃时间」应用置顶与手动钉住顺序。
 * 返回的每个元素代表一个顶层槽位，供 `PROJECT_PREVIEW_LIMIT` 计数及拖拽钉住下标严格对齐。
 */
export function orderForkedGroupConversations(
  conversations: readonly ConversationListItem[],
  pins: readonly ConversationPin[],
): ForkConversationGroup[] {
  const groups = buildForkGroups(conversations)
  if (groups.length <= 1) return groups
  const sortable = groups.map((group) => ({
    id: group.root.id,
    updated_at: group.effectiveUpdatedAt,
    pinned: group.root.pinned,
    group,
  }))
  return orderGroupConversations(sortable, [...pins]).map((entry) => entry.group)
}

/**
 * 「最近」平铺时间线排序：先按分叉关系收拢，再按置顶优先 + 家族最新活跃时间倒序。
 * 这样主对话即使多日未聊，只要其子分支刚产生回复，整组也会上浮到顶部。
 */
export function orderForkedRecentConversations(
  conversations: readonly ConversationListItem[],
): ForkConversationGroup[] {
  const groups = buildForkGroups(conversations)
  if (groups.length <= 1) return groups
  const sorted = [...groups].sort((a, b) => b.effectiveUpdatedAt - a.effectiveUpdatedAt)
  return partitionPinnedFirst(
    sorted.map((group) => ({ pinned: group.root.pinned, group })),
  ).map((entry) => entry.group)
}

/** 将已排好序的顶层组还原为列表项数组（根在前、子紧随其后），便于传给 ConversationList。 */
export function flattenForkGroups(groups: readonly ForkConversationGroup[]): ConversationListItem[] {
  const out: ConversationListItem[] = []
  for (const group of groups) {
    out.push(group.root)
    for (const child of group.children) out.push(child)
  }
  return out
}
