import { useEffect, useMemo, useState, useSyncExternalStore } from 'react'
import { environmentView } from '../../api/environmentView'
import { chatApi } from '../api'
import { displayConversationTitle, isPlaceholderTitle } from '../conversationTitle'
import type { ConversationListItem, ConversationSearchHit } from '../types'

export interface ComposerConversationItem {
  id: string
  title: string
  preview?: string
  updatedAt?: number
  folder?: string | null
  projectId?: string | null
  setId?: string | null
  botId?: string | null
  archived?: boolean
  messageCount?: number
}

const EMPTY_ITEMS: readonly ComposerConversationItem[] = []
const storeByEnv = new Map<string, readonly ComposerConversationItem[]>()
const fetchedAtByEnv = new Map<string, number>()
const inflightByEnv = new Map<string, Promise<void>>()
const listeners = new Set<() => void>()
const FRESH_TTL_MS = 60_000
const EMPTY_TTL_MS = 10_000
const MAX_TITLE_CHARS = 48

function currentEnvKey(): string {
  return environmentView().environmentId ?? 'local'
}

function emitChange() {
  for (const listener of listeners) listener()
}

function toComposerConversationItem(
  item: ConversationListItem | ConversationSearchHit | ComposerConversationItem,
): ComposerConversationItem {
  const rawTitle = displayConversationTitle(item.title, item.preview)
  const title = rawTitle || item.title?.trim() || ''
  return {
    id: item.id,
    title,
    preview: item.preview,
    updatedAt: 'updatedAt' in item && item.updatedAt !== undefined
      ? item.updatedAt
      : 'updated_at' in item ? item.updated_at : undefined,
    folder: item.folder ?? null,
    projectId: 'projectId' in item && item.projectId !== undefined
      ? item.projectId
      : 'project_id' in item ? (item.project_id ?? null) : null,
    setId: 'setId' in item && item.setId !== undefined
      ? item.setId
      : 'set_id' in item ? (item.set_id ?? null) : null,
    botId: 'botId' in item && item.botId !== undefined
      ? item.botId
      : 'bot_id' in item ? (item.bot_id ?? null) : null,
    archived: item.archived,
    messageCount: 'messageCount' in item && item.messageCount !== undefined
      ? item.messageCount
      : 'message_count' in item ? item.message_count : undefined,
  }
}

function isMentionableConversation(item: ComposerConversationItem): boolean {
  if (!item.id || item.archived) return false
  if (item.messageCount === 0 && !item.preview?.trim() && (!item.title || isPlaceholderTitle(item.title))) {
    return false
  }
  return Boolean(item.title.trim() || item.preview?.trim())
}

export function setComposerConversationsLocal(
  items: ReadonlyArray<ConversationListItem | ComposerConversationItem>,
  envKey = currentEnvKey(),
) {
  const normalized = items
    .map(toComposerConversationItem)
    .filter(isMentionableConversation)
  storeByEnv.set(envKey, normalized)
  fetchedAtByEnv.set(envKey, Date.now())
  emitChange()
}

export function clearComposerConversationsLocal() {
  storeByEnv.clear()
  fetchedAtByEnv.clear()
  inflightByEnv.clear()
  emitChange()
}

export function refreshComposerConversations(envKey = currentEnvKey()): Promise<void> {
  const existing = inflightByEnv.get(envKey)
  if (existing) return existing
  if (typeof chatApi.getConversations !== 'function') {
    return Promise.resolve()
  }
  const task = chatApi
    .getConversations(0, 60)
    .then((items) => {
      if (envKey !== currentEnvKey()) return
      storeByEnv.set(
        envKey,
        items.map(toComposerConversationItem).filter(isMentionableConversation),
      )
      fetchedAtByEnv.set(envKey, Date.now())
      emitChange()
    })
    .catch(() => {
      // Leave cache untouched so reopening `@` can retry cleanly.
    })
    .finally(() => {
      inflightByEnv.delete(envKey)
    })
  inflightByEnv.set(envKey, task)
  return task
}

export function useComposerConversationsSnapshot(): readonly ComposerConversationItem[] {
  const envKey = currentEnvKey()
  return useSyncExternalStore(
    (cb) => {
      listeners.add(cb)
      return () => listeners.delete(cb)
    },
    () => storeByEnv.get(envKey) ?? EMPTY_ITEMS,
  )
}

export function resolveConversationMentionTitle(
  conversations: readonly ComposerConversationItem[],
  conversationId: string,
  fallbackTitle: string,
): string {
  const hit = conversations.find((item) => item.id === conversationId)
  return hit?.title?.trim() || fallbackTitle
}

const CONVERSATION_CATEGORY_QUERIES = new Set(['对话', '会话', '聊天', 'chat', 'chats', 'conv', 'conversation', 'conversations'])

export function isConversationCategoryQuery(query: string): boolean {
  return CONVERSATION_CATEGORY_QUERIES.has(query.trim().toLowerCase())
}

export interface ComposerConversationSearchResult {
  query: string
  items: ComposerConversationItem[]
  ready: boolean
}

export function useComposerConversations(
  query: string | null,
  currentConversationId?: string | null,
): ComposerConversationSearchResult | null {
  const envKey = currentEnvKey()
  const cached = useComposerConversationsSnapshot()
  const [remote, setRemote] = useState<{
    envKey: string
    query: string
    items: ComposerConversationItem[]
  } | null>(null)

  useEffect(() => {
    if (query === null) return
    const age = Date.now() - (fetchedAtByEnv.get(envKey) ?? 0)
    const ttl = cached.length > 0 ? FRESH_TTL_MS : EMPTY_TTL_MS
    if (!storeByEnv.has(envKey) || age > ttl) {
      void refreshComposerConversations(envKey)
    }
  }, [cached.length, envKey, query])

  useEffect(() => {
    if (query === null) {
      setRemote(null)
      return
    }
    const trimmed = query.trim()
    if (!trimmed || isConversationCategoryQuery(trimmed) || typeof chatApi.searchConversations !== 'function') {
      setRemote(null)
      return
    }
    let cancelled = false
    const timer = window.setTimeout(() => {
      void chatApi
        .searchConversations(trimmed, 15)
        .then((hits) => {
          if (cancelled || envKey !== currentEnvKey()) return
          const normalized = hits
            .map(toComposerConversationItem)
            .filter(isMentionableConversation)
          setRemote({ envKey, query: trimmed, items: normalized })
        })
        .catch(() => {
          if (!cancelled) setRemote({ envKey, query: trimmed, items: [] })
        })
    }, 180)
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [envKey, query])

  return useMemo(() => {
    if (query === null) return null
    const trimmed = query.trim()
    const q = trimmed.toLowerCase()
    const seen = new Set<string>()
    const merged: ComposerConversationItem[] = []
    const pushIfAllowed = (item: ComposerConversationItem) => {
      if (!item.id || item.id === currentConversationId || seen.has(item.id)) return
      if (!isMentionableConversation(item)) return
      seen.add(item.id)
      merged.push(item)
    }

    if (!q || isConversationCategoryQuery(q)) {
      for (const item of cached) pushIfAllowed(item)
      return {
        query,
        items: merged.slice(0, !q ? 6 : 12),
        ready: storeByEnv.has(envKey) || cached.length > 0,
      }
    }

    for (const item of cached) {
      const title = item.title.toLowerCase()
      const preview = (item.preview ?? '').toLowerCase()
      const folder = (item.folder ?? '').toLowerCase()
      if (title.includes(q) || preview.includes(q) || folder.includes(q)) {
        pushIfAllowed(item)
      }
    }
    const remoteMatches = remote && remote.envKey === envKey && remote.query === trimmed
      ? remote.items
      : null
    if (remoteMatches) {
      for (const item of remoteMatches) pushIfAllowed(item)
    }

    merged.sort((a, b) => {
      const rank = (item: ComposerConversationItem) => {
        const title = item.title.toLowerCase()
        if (title === q) return 0
        if (title.startsWith(q)) return 1
        if (title.includes(q)) return 2
        return 3
      }
      const diff = rank(a) - rank(b)
      if (diff !== 0) return diff
      return (b.updatedAt ?? 0) - (a.updatedAt ?? 0)
    })

    return {
      query,
      items: merged.slice(0, 10),
      ready: Boolean(remoteMatches) || storeByEnv.has(envKey),
    }
  }, [cached, currentConversationId, envKey, query, remote])
}

function isBoundaryBefore(value: string, start: number): boolean {
  return start === 0 || /[\s\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}，。！？；：（）【】,.!?;:()[\]"'“”‘’]/u.test(value[start - 1])
}

function isValidConversationId(id: string): boolean {
  return Boolean(id) && id.length <= 128 && !id.includes('..') && /^[A-Za-z0-9_.:-]+$/.test(id)
}

export function sanitizeConversationMentionTitle(rawTitle: string): string {
  const flat = rawTitle
    .replace(/[\r\n\t]+/g, ' ')
    .replace(/\s+/g, ' ')
    .replace(/\[/g, '（')
    .replace(/\]/g, '）')
    .trim()
  if (!flat) return '对话'
  const chars = Array.from(flat)
  return chars.length > MAX_TITLE_CHARS
    ? `${chars.slice(0, MAX_TITLE_CHARS - 1).join('')}…`
    : flat
}

export function formatComposerConversationMention(conversationId: string, title: string): string {
  return `@[${sanitizeConversationMentionTitle(title)}](chat:${conversationId.trim()})`
}

export interface ConversationMentionMatch {
  start: number
  end: number
  token: string
  conversationId: string
  title: string
}

export function findConversationMentions(value: string): ConversationMentionMatch[] {
  if (!value.includes('@[')) return []
  const matches: ConversationMentionMatch[] = []
  let codeFence = ''
  for (let i = 0; i < value.length; i++) {
    if (value[i] === '`') {
      let end = i + 1
      while (value[end] === '`') end++
      const fence = value.slice(i, end)
      if (!codeFence) codeFence = fence
      else if (fence === codeFence) codeFence = ''
      i = end - 1
      continue
    }
    if (codeFence || value[i] !== '@' || value[i + 1] !== '[' || !isBoundaryBefore(value, i)) {
      continue
    }
    const closeBracket = value.indexOf('](chat:', i + 2)
    if (closeBracket === -1) continue
    const rawTitle = value.slice(i + 2, closeBracket)
    if (!rawTitle.trim() || /[\r\n\]]/.test(rawTitle)) continue
    const idStart = closeBracket + '](chat:'.length
    const closeParen = value.indexOf(')', idStart)
    if (closeParen === -1) continue
    const conversationId = value.slice(idStart, closeParen).trim()
    if (!isValidConversationId(conversationId)) continue
    const end = closeParen + 1
    matches.push({
      start: i,
      end,
      token: value.slice(i, end),
      conversationId,
      title: rawTitle.trim(),
    })
    i = end - 1
  }
  return matches
}

export function parseConversationMentionRef(raw: string): { conversationId: string; title: string } | null {
  const trimmed = raw.trim()
  if (!trimmed.startsWith('@[')) return null
  const matches = findConversationMentions(trimmed)
  if (matches.length !== 1 || matches[0].start !== 0 || matches[0].end !== trimmed.length) {
    return null
  }
  return {
    conversationId: matches[0].conversationId,
    title: matches[0].title,
  }
}

export function prettifyConversationMentions(value: string): string {
  const matches = findConversationMentions(value)
  if (matches.length === 0) return value
  let out = ''
  let cursor = 0
  for (const m of matches) {
    out += value.slice(cursor, m.start)
    out += `@${m.title}`
    cursor = m.end
  }
  out += value.slice(cursor)
  return out
}

export function normalizeConversationMentionsForMarkdown(content: string): string {
  if (!content || !content.includes('@[')) return content
  const lines = content.split('\n')
  let inFence = false
  let fenceMarker = ''
  const outLines: string[] = []
  for (const line of lines) {
    const trimmed = line.trimStart()
    const fenceMatch = /^(`{3,}|~{3,})/.exec(trimmed)
    if (fenceMatch) {
      const marker = fenceMatch[1][0]
      if (!inFence) {
        inFence = true
        fenceMarker = marker
      } else if (marker === fenceMarker && trimmed.slice(fenceMatch[1].length).trim() === '') {
        inFence = false
        fenceMarker = ''
      }
      outLines.push(line)
      continue
    }
    if (inFence || !line.includes('@[')) {
      outLines.push(line)
      continue
    }
    const matches = findConversationMentions(line)
    if (matches.length === 0) {
      outLines.push(line)
      continue
    }
    let built = ''
    let cursor = 0
    for (const m of matches) {
      built += line.slice(cursor, m.start)
      built += `\`${m.token}\``
      cursor = m.end
    }
    built += line.slice(cursor)
    outLines.push(built)
  }
  return outLines.join('\n')
}

export function createConversationIconElement(size = 14): SVGSVGElement {
  const svgNs = 'http://www.w3.org/2000/svg'
  const svg = document.createElementNS(svgNs, 'svg')
  svg.setAttribute('aria-hidden', 'true')
  svg.setAttribute('focusable', 'false')
  svg.setAttribute('width', String(size))
  svg.setAttribute('height', String(size))
  svg.setAttribute('viewBox', '0 0 24 24')
  svg.setAttribute('fill', 'none')
  svg.setAttribute('stroke', 'currentColor')
  svg.setAttribute('stroke-width', '1.85')
  svg.setAttribute('stroke-linecap', 'round')
  svg.setAttribute('stroke-linejoin', 'round')
  svg.setAttribute('class', 'inline-block shrink-0')
  const paths = [
    'M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z',
    'M13 8H7',
    'M17 12H7',
  ]
  for (const d of paths) {
    const p = document.createElementNS(svgNs, 'path')
    p.setAttribute('d', d)
    svg.append(p)
  }
  return svg
}
