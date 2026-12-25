import { updateComposerDraft, type BotDirectReplyQuote } from './composerDraft'
import { restoreImageReferences } from './attachmentPresentation'
import type { PendingAttachment } from './types'
import type { ChatQuoteSource } from './chatQuote'

type Listener = (text: string) => void
type QuoteListener = (text: string, source?: ChatQuoteSource) => void

// Cached chat and center pages can coexist; the latest mounted composer owns insertion.
const listeners: { listener: QuoteListener; conversationId?: string | null }[] = []

export function onComposerInsert(listener: QuoteListener, conversationId?: string | null): () => void {
  const registration = { listener, conversationId }
  listeners.push(registration)
  return () => {
    const index = listeners.indexOf(registration)
    if (index >= 0) listeners.splice(index, 1)
  }
}

export function insertIntoComposer(text: string, source?: ChatQuoteSource, conversationId?: string | null): boolean {
  const target = (conversationId ? listeners.filter(item => item.conversationId === conversationId) : listeners).at(-1)
  if (!target) return false
  target.listener(text, source)
  return true
}

// 文本直插信道（Right Dock「插入 @ 引用」等）：与上面的引用卡片信道并列，
// 区别是文本直接进输入框正文而不是挂成引用卡片。卸载后恢复之前挂载的输入框。
const textListeners: { listener: Listener; draftKey?: string }[] = []

export function onComposerTextInsert(cb: Listener, draftKey?: string): () => void {
  const registration = { listener: cb, draftKey }
  textListeners.push(registration)
  return () => {
    const index = textListeners.indexOf(registration)
    if (index >= 0) textListeners.splice(index, 1)
  }
}

export function hasActiveComposerForDraft(targetDraftKey: string): boolean {
  return textListeners[textListeners.length - 1]?.draftKey === targetDraftKey
}

export function mergeTextIntoComposerDraft(
  targetDraftKey: string,
  text: string,
  attachments: PendingAttachment[] = [],
  botDirectReply?: BotDirectReplyQuote,
): void {
  if (!text && attachments.length === 0 && !botDirectReply) return
  updateComposerDraft(targetDraftKey, (current) => {
    const restored = restoreImageReferences(text, attachments)
    const needsSpace = restored.text.length > 0 && current.input.length > 0
      && !current.input.endsWith(' ')
      && !current.input.endsWith('\n')
    const prefix = needsSpace ? `${current.input} ` : current.input
    const existing = restored.attachments.some(attachment => attachment.offset !== undefined)
      ? current.attachments.map(attachment => ({ ...attachment, offset: Math.min(attachment.offset ?? current.input.length, current.input.length) }))
      : current.attachments
    return {
      ...current,
      input: prefix + restored.text,
      attachments: [...existing, ...restored.attachments
        .filter(attachment => !current.attachments.some(existingItem => existingItem.path === attachment.path))
        .map(attachment => attachment.offset === undefined ? attachment : { ...attachment, offset: prefix.length + attachment.offset })],
      ...(botDirectReply ? { botDirectReply } : {}),
    }
  })
}

export function insertTextIntoComposer(text: string, attachments: PendingAttachment[] = []): void {
  if (!text && attachments.length === 0) return
  const active = textListeners[textListeners.length - 1]
  const textDraftKey = active?.draftKey
  // 文本信号和会话切换可能发生在同一次 React 更新里（首条「回到这里」会从底栏
  // InputBar 切到欢迎页 InputBar）。只 setState 会把文字留在即将卸载的旧组件里；先同步写入
  // 当前草稿，使新挂载的 InputBar 也能读到。随后 listener 仍负责即时更新未卸载的输入框。
  if (textDraftKey) {
    mergeTextIntoComposerDraft(textDraftKey, text, attachments)
  }
  active?.listener(text)
}
