import { environmentView } from '../api/environmentView'
import {
  clearClientCacheStore,
  deleteClientCache,
  isClientCacheIndexedDbAvailable,
  listClientCache,
  listClientCacheFallbackSync,
  readClientCacheFallbackSync,
  writeClientCache,
} from '../utils/clientCacheDb'
import type { ChatQuote, ChatQuoteSource } from './chatQuote'
import type { PendingAttachment } from './types'

export type ComposerAttachment = PendingAttachment & { offset?: number }
export type BotDirectReplyQuote = { messageId: string; label: string }

/**
 * 输入框草稿暂存：切换对话/页面导致 InputBar 卸载重挂时，保住已打的字、引用、直接回复与附件。
 * - 内存 Map 始终提供即时同步读写，保留会话内的附件与错误状态。
 * - 纯文本、引用与 `botDirectReply` 按设备+会话防抖持久化到统一 IndexedDB（`composer-draft` 表，14 天上限），
 *   清空或发送时立即清除；绝不持久化二进制附件或可能跨重启失效的临时文件路径。
 */
export interface ComposerDraft {
  input: string
  quotes: ChatQuote[]
  attachments: ComposerAttachment[]
  attachmentError?: string
  botDirectReply?: BotDirectReplyQuote
}

interface PersistedComposerDraft {
  readonly input: string
  readonly quotes: ChatQuote[]
  readonly botDirectReply?: BotDirectReplyQuote
}

const NEW_CHAT_KEY = '__new__'
const COMPOSER_DRAFT_SCHEMA_VERSION = 1
const DRAFT_PERSIST_DEBOUNCE_MS = 250

const drafts = new Map<string, ComposerDraft>()
const listeners = new Set<(key: string, draft: ComposerDraft) => void>()
const modifiedKeys = new Set<string>()
const pendingWrites = new Map<
  string,
  {
    timer: ReturnType<typeof setTimeout>
    payload: PersistedComposerDraft
  }
>()

let hydrationPromise: Promise<void> | null = null
let resetGeneration = 0

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function isValidBotDirectReplyQuote(value: unknown): value is BotDirectReplyQuote {
  return isRecord(value) && typeof value.messageId === 'string' && typeof value.label === 'string'
}

function isValidChatQuoteSource(value: unknown): value is ChatQuoteSource {
  return (
    isRecord(value)
    && typeof value.messageId === 'string'
    && value.messageId.length > 0
    && typeof value.scope === 'string'
    && typeof value.start === 'number'
    && Number.isSafeInteger(value.start)
    && value.start >= 0
    && typeof value.length === 'number'
    && Number.isSafeInteger(value.length)
    && value.length > 0
    && typeof value.prefix === 'string'
    && value.prefix.length > 0
    && value.prefix.length <= value.length
    && typeof value.suffix === 'string'
    && value.suffix.length <= value.length
  )
}

function isValidChatQuote(value: unknown): value is ChatQuote {
  if (typeof value === 'string') return true
  if (!isRecord(value) || typeof value.text !== 'string') return false
  if (value.comment !== undefined && typeof value.comment !== 'string') return false
  if (value.source !== undefined && !isValidChatQuoteSource(value.source)) return false
  return true
}

function cloneChatQuote(quote: ChatQuote): ChatQuote {
  if (typeof quote === 'string') return quote
  return {
    text: quote.text,
    ...(quote.comment !== undefined ? { comment: quote.comment } : {}),
    ...(quote.source ? { source: { ...quote.source } } : {}),
  }
}

function isValidPersistedComposerDraft(payload: unknown): payload is PersistedComposerDraft {
  if (!isRecord(payload)) return false
  if (typeof payload.input !== 'string') return false
  if (!Array.isArray(payload.quotes) || !payload.quotes.every(isValidChatQuote)) {
    return false
  }
  if (payload.botDirectReply !== undefined && !isValidBotDirectReplyQuote(payload.botDirectReply)) {
    return false
  }
  return Boolean(payload.input || payload.quotes.length > 0 || payload.botDirectReply)
}

function extractDraftEnvironmentId(key: string): string {
  if (key.startsWith('[')) {
    try {
      const parsed: unknown = JSON.parse(key)
      if (Array.isArray(parsed) && typeof parsed[0] === 'string') return parsed[0]
    } catch {
      // Fall through to empty primary environment scope.
    }
  }
  return ''
}

function toPersistedDraft(draft: ComposerDraft): PersistedComposerDraft | null {
  if (!draft.input && draft.quotes.length === 0 && !draft.botDirectReply) return null
  return {
    input: draft.input,
    quotes: draft.quotes.map(cloneChatQuote),
    ...(draft.botDirectReply ? { botDirectReply: { ...draft.botDirectReply } } : {}),
  }
}

function fromPersistedDraft(persisted: PersistedComposerDraft): ComposerDraft {
  return {
    input: persisted.input,
    quotes: persisted.quotes.map(cloneChatQuote),
    attachments: [],
    ...(persisted.botDirectReply ? { botDirectReply: { ...persisted.botDirectReply } } : {}),
  }
}

export function isEmptyDraft(draft: ComposerDraft): boolean {
  return (
    !draft.input &&
    draft.quotes.length === 0 &&
    draft.attachments.length === 0 &&
    !draft.attachmentError &&
    !draft.botDirectReply
  )
}

function cancelPendingPersist(key: string): boolean {
  const pending = pendingWrites.get(key)
  if (!pending) return false
  clearTimeout(pending.timer)
  pendingWrites.delete(key)
  return true
}

function persistNow(key: string, payload: PersistedComposerDraft): Promise<boolean> {
  return writeClientCache('composer-draft', key, payload, {
    schemaVersion: COMPOSER_DRAFT_SCHEMA_VERSION,
    environmentId: extractDraftEnvironmentId(key),
  })
}

function schedulePersist(key: string, payload: PersistedComposerDraft): void {
  cancelPendingPersist(key)
  const generation = resetGeneration
  const timer = setTimeout(() => {
    pendingWrites.delete(key)
    if (generation !== resetGeneration) return
    void persistNow(key, payload)
  }, DRAFT_PERSIST_DEBOUNCE_MS)
  pendingWrites.set(key, { timer, payload })
}

function applyHydratedDraft(key: string, payload: PersistedComposerDraft, notify: boolean): void {
  if (modifiedKeys.has(key) || drafts.has(key)) return
  const restored = fromPersistedDraft(payload)
  drafts.set(key, restored)
  if (notify) {
    for (const listener of listeners) listener(key, restored)
  }
}

function triggerHydration(): Promise<void> {
  if (!isClientCacheIndexedDbAvailable()) {
    const rows = listClientCacheFallbackSync<PersistedComposerDraft>('composer-draft', {
      schemaVersion: COMPOSER_DRAFT_SCHEMA_VERSION,
      validate: isValidPersistedComposerDraft,
    })
    for (const { key, entry } of rows) {
      applyHydratedDraft(key, entry.payload, true)
    }
    return Promise.resolve()
  }

  if (!hydrationPromise) {
    const generation = resetGeneration
    hydrationPromise = listClientCache<PersistedComposerDraft>('composer-draft', {
      schemaVersion: COMPOSER_DRAFT_SCHEMA_VERSION,
      validate: isValidPersistedComposerDraft,
    })
      .then((rows) => {
        if (generation !== resetGeneration) return
        for (const { key, entry } of rows) {
          applyHydratedDraft(key, entry.payload, true)
        }
      })
      .catch(() => {
        // Unavailable IndexedDB degrades gracefully to in-memory drafts.
      })
  }
  return hydrationPromise
}

/** Hydrates persisted text/quote drafts from IndexedDB into the in-memory store. */
export function hydrateComposerDrafts(): Promise<void> {
  return triggerHydration()
}

/** Immediately writes any debounced composer draft edits to IndexedDB. */
export async function flushComposerDraftPersistence(): Promise<void> {
  const entries = [...pendingWrites.entries()]
  pendingWrites.clear()
  for (const [, pending] of entries) {
    clearTimeout(pending.timer)
  }
  await Promise.all(entries.map(([key, pending]) => persistNow(key, pending.payload)))
}

export function subscribeComposerDraft(listener: (key: string, draft: ComposerDraft) => void) {
  listeners.add(listener)
  if (isClientCacheIndexedDbAvailable()) {
    void triggerHydration()
  }
  return () => {
    listeners.delete(listener)
  }
}

/** A pending operation follows only an explicitly committed draft migration. */
const operations = new Set<{ key: string; removedPaths?: Set<string> }>()
export function registerComposerDraftScope(scope: { key: string }) {
  operations.add(scope)
  if (isClientCacheIndexedDbAvailable()) {
    void triggerHydration()
  }
  return () => {
    operations.delete(scope)
  }
}
export function beginComposerDraftOperation(key: string) {
  const scope = { key, view: environmentView() }
  return Object.assign(scope, { release: registerComposerDraftScope(scope) })
}

/** Pending attachments outlive a composer instance and follow draft migration. */
export function beginComposerAttachmentOperation(key: string) {
  const scope = { key, removedPaths: new Set<string>(), view: environmentView() }
  return Object.assign(scope, { release: registerComposerDraftScope(scope) })
}

export function invalidateComposerAttachmentPath(key: string, path: string): void {
  for (const scope of operations) {
    if (scope.key === key) scope.removedPaths?.add(path)
  }
}

export interface DraftTarget {
  projectId?: string | null
  setId?: string | null
  botId?: string | null
}

export function draftKey(
  conversationId: string | null | undefined, { environmentId } = environmentView(), target?: DraftTarget,
): string {
  if (!conversationId && target) {
    const { projectId, setId, botId } = target
    if (projectId || setId || botId) return JSON.stringify([
      environmentId, NEW_CHAT_KEY, projectId ?? null, setId ?? null, botId ?? null,
    ])
  }
  const id = conversationId || NEW_CHAT_KEY
  return environmentId ? JSON.stringify([environmentId, id]) : id
}

export function getComposerDraft(key: string): ComposerDraft | undefined {
  const existing = drafts.get(key)
  if (existing) return existing
  if (!modifiedKeys.has(key)) {
    if (!isClientCacheIndexedDbAvailable()) {
      const persisted = readClientCacheFallbackSync<PersistedComposerDraft>('composer-draft', key, {
        schemaVersion: COMPOSER_DRAFT_SCHEMA_VERSION,
        validate: isValidPersistedComposerDraft,
      })
      if (persisted) {
        const restored = fromPersistedDraft(persisted.payload)
        drafts.set(key, restored)
        return restored
      }
    } else {
      void triggerHydration()
    }
  }
  return undefined
}

export function setComposerDraft(key: string, draft: ComposerDraft): void {
  const hadDraft = drafts.has(key)
  const hadPendingWrite = pendingWrites.has(key)

  if (isEmptyDraft(draft)) {
    drafts.delete(key)
    // Only clear persisted storage when an existing draft is explicitly cleared/sent;
    // an empty-to-empty write during initial mount must not wipe a draft before hydration completes.
    if (hadDraft || hadPendingWrite) {
      cancelPendingPersist(key)
      modifiedKeys.add(key)
      void deleteClientCache('composer-draft', key)
    }
  } else {
    drafts.set(key, draft)
    modifiedKeys.add(key)
    const persisted = toPersistedDraft(draft)
    if (persisted) {
      schedulePersist(key, persisted)
    } else {
      cancelPendingPersist(key)
      void deleteClientCache('composer-draft', key)
    }
  }
  for (const listener of listeners) listener(key, draft)
}

/** 异步附件结果只修改启动时的草稿，不覆盖期间输入的正文和引用。 */
export function updateComposerDraft(key: string, update: (draft: ComposerDraft) => ComposerDraft): void {
  setComposerDraft(key, update(getComposerDraft(key) ?? { input: '', quotes: [], attachments: [] }))
}

/**
 * 新建会话落库拿到真 id 时，把占位键上的草稿**搬**到真 id 下。
 *
 * 切 plan 模式（以及任何需要先建会话的操作）会让 conversationId 从 undefined
 * 变成真 id，草稿键随之从 NEW_CHAT_KEY 变成该 id。调用方的回填逻辑若把这当成「切到了另一条
 * 会话」，就会把用户刚打的字清掉，且切回原模式也不还原（真 id 不会变回 undefined）。
 *
 * 搬而不是拷：占位键必须腾空，否则下次新建会话又会捡到这条已归属别人的草稿。
 * 目标键已有草稿时不动（那是它自己的，优先），返回 false 让调用方走正常回填。
 */
export function migrateNewChatDraft(fromKey: string, toKey: string, target?: DraftTarget): boolean {
  if (fromKey !== draftKey(null, undefined, target) || toKey === draftKey(null)) return false
  return migrateComposerDraft(fromKey, toKey)
}

/** Move a scoped reading draft and its pending attachment operations to its real conversation. */
export function migrateComposerDraft(fromKey: string, toKey: string): boolean {
  if (fromKey === toKey || drafts.has(toKey)) return false
  const draft = drafts.get(fromKey)
  let migrated = Boolean(draft)
  for (const scope of operations) {
    if (scope.key === fromKey) {
      scope.key = toKey
      migrated = true
    }
  }
  if (draft) setComposerDraft(toKey, draft)
  const hadFrom = drafts.delete(fromKey)
  const hadPending = cancelPendingPersist(fromKey)
  if (hadFrom || hadPending) {
    modifiedKeys.add(fromKey)
    void deleteClientCache('composer-draft', fromKey)
  }
  return migrated
}

/** Test-only helper: resets in-memory draft state; optionally keeps persisted storage to simulate restarts. */
export function resetComposerDraftsForTests({ keepStorage = false } = {}): void {
  resetGeneration += 1
  for (const [, pending] of pendingWrites) {
    clearTimeout(pending.timer)
  }
  pendingWrites.clear()
  drafts.clear()
  modifiedKeys.clear()
  hydrationPromise = null
  if (!keepStorage) {
    void clearClientCacheStore('composer-draft')
  }
}
