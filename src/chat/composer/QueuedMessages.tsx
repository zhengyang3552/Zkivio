import { ArrowUp, Clock3, Pencil, X } from 'lucide-react'
import { IconButton } from '../../components/Button'
import { MessageBubble } from '../MessageBubble'
import { isQueuedSubmitted, type QueuedMessage } from '../hooks/useMessageQueue'
import { i18n, type Lang } from '../../components/i18n'

interface QueuedMessagesProps {
  messages: QueuedMessage[]
  conversationId?: string | null
  canInsert?: boolean
  running?: boolean
  onInsert?: (messageId: string) => void
  onRemove?: (messageId: string) => void
  onRestore?: (messageId: string) => void
  lang: Lang
}

/** Pending messages share the transcript's user bubble; promotion is an explicit action. */
export function QueuedMessages({
  messages, conversationId, canInsert = true, running = false, onInsert, onRemove, onRestore, lang,
}: QueuedMessagesProps) {
  if (messages.length === 0) return null
  const t = i18n[lang]
  return (
    <div className="not-prose w-full">
      {messages.map(message => {
        const submitted = isQueuedSubmitted(message)
        const insertEnabled = canInsert && !(running && message.botDirectReply)
        return (
          <div key={message.id} data-chat-message-list-item="injected-user">
            <MessageBubble conversationId={conversationId} message={{
              id: message.id, role: 'user', content: message.content, timestamp: 0,
              attachments: message.attachments,
            }} />
            {!submitted && (() => {
              const statusText = message.needsReview
                ? lang === 'zh' ? '发送结果尚未确认，请先查看原对话，避免重复发送。' : 'Delivery is unconfirmed. Check the original conversation before retrying.'
                : message.steerRejected ? t.chatSteerRejected : message.followUpRejected ? t.chatFollowUpRejected : t.chatQueuedWaiting
              return (
                <div className="flex min-w-0 items-center justify-end gap-1 pb-2 text-xs text-neutral-500">
                  <Clock3 size={12} className="shrink-0" aria-hidden="true" />
                  <span role="status" className="min-w-0 truncate whitespace-nowrap" title={statusText}>{statusText}</span>
                  {message.botDirectReply && <span className="max-w-[40%] shrink-0 truncate whitespace-nowrap" title={message.botDirectReply.label}>· {message.botDirectReply.label}</span>}
                  {onInsert && !message.needsReview && message.kind !== 'compact' && (
                    <span className="shrink-0"><IconButton size="xs" variant="ghost" label={t.chatQueueInsert}
                      title={insertEnabled ? t.chatQueueInsert : t.chatQueueInsertUnavailable}
                      disabled={!insertEnabled} onClick={() => onInsert(message.id)}>
                      <ArrowUp size={13} />
                    </IconButton></span>
                  )}
                  {onRestore && (
                    <span className="shrink-0"><IconButton size="xs" variant="ghost" label={t.chatQueueRestore}
                      onClick={() => onRestore(message.id)}><Pencil size={13} /></IconButton></span>
                  )}
                  {onRemove && (
                    <span className="shrink-0"><IconButton size="xs" variant="ghost" label={t.chatQueueRemove}
                      onClick={() => onRemove(message.id)}><X size={13} /></IconButton></span>
                  )}
                </div>
              )
            })()}
          </div>
        )
      })}
    </div>
  )
}
