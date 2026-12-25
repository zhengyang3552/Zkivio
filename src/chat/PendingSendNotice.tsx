import { memo, useEffect, useState, useSyncExternalStore } from 'react'
import type { EnvironmentView } from '../api/environmentView'
import { Button } from '../components/Button'
import { chatApiFor } from './api'
import { forgetPendingSend, pendingSend, subscribePendingSends, verifySend } from './pendingSends'

export const PendingSendNotice = memo(function PendingSendNotice({ view, conversationId, zh }: {
  view: EnvironmentView; conversationId: string; zh: boolean
}) {
  const id = useSyncExternalStore(subscribePendingSends, () => pendingSend(view, conversationId))
  const [attempt, setAttempt] = useState(0)
  const [checking, setChecking] = useState(false)
  useEffect(() => {
    if (!id) return
    let live = true
    const refresh = () => setAttempt(n => n + 1)
    let timer: number | undefined
    const read = chatApiFor(view).getConversationWindow
    const check = async (n: number) => {
      setChecking(true)
      const found = await verifySend(view, conversationId, id, read)
      if (!live) return
      setChecking(false)
      if (found) forgetPendingSend(view, conversationId, id)
      else if (n < 3) timer = window.setTimeout(() => void check(n + 1), 1500 * 2 ** n)
    }
    void check(0)
    window.addEventListener('online', refresh)
    window.addEventListener('focus', refresh)
    return () => {
      live = false
      window.clearTimeout(timer)
      window.removeEventListener('online', refresh)
      window.removeEventListener('focus', refresh)
    }
  }, [view, conversationId, id, attempt])
  if (!id) return null
  const text = zh ? '上一条消息的送达状态待确认，请勿重复发送。' : 'Delivery is unconfirmed. Check before resending.'
  return <div role="status" className="flex min-w-0 items-center gap-2 text-xs">
    <span className="min-w-0 flex-1 truncate whitespace-nowrap" title={text}>{text}</span>
    <span className="flex shrink-0 items-center gap-2">
      <Button size="sm" disabled={checking} onClick={() => setAttempt(n => n + 1)}>
        {zh ? '核对消息' : 'Check delivery'}
      </Button>
      <Button size="sm" variant="ghost" onClick={() => forgetPendingSend(view, conversationId, id)}>
        {zh ? '移除提醒' : 'Dismiss'}
      </Button>
    </span>
  </div>
})
