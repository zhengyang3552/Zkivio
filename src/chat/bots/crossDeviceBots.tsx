import { useEffect, useRef, useState } from 'react'
import { ArrowRight, CircleHelp, ClipboardList, History, Plus, Quote, RefreshCw, Send, UserRound } from 'lucide-react'
import { DeviceBotAvatar } from './DeviceBotAvatar'
import { Button, IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import { Select, TextArea, Toggle } from '../../settings/public/controls'
import {
  RETURN_EVENT, botKey, botLabel, transferMode, deliveryHistory, hostDeliveryHistory, hostState,
  forgetDelivery, forwardToBot, inspectDelivery, readHostStatus, recentBotText, returnToBot,
  type BotEndpoint, type Delivery, type DeliveryState, type DeviceBot, type ForwardedText,
} from './crossDeviceDelivery'

interface Props {
  initialBot?: BotEndpoint
  zh: boolean
  bots: readonly DeviceBot[]
  onOpen: (environmentId: string, conversationId: string) => void
}

const noteStyle = 'text-xs leading-relaxed text-[var(--text-muted)]'
const previewStyle = 'custom-scrollbar max-h-48 overflow-auto whitespace-pre-wrap [overflow-wrap:anywhere] rounded-lg bg-[var(--theme-surface-hover)] p-3 text-sm'
const rowStyle = 'flex flex-wrap items-center gap-2'
const options = (bots: readonly DeviceBot[]) => bots.map(bot => ({ value: botKey(bot), label: botLabel(bot) }))

export function CrossDeviceBots({ zh, bots, onOpen, initialBot }: Props) {
  const [fromId, setFrom] = useState(() => initialBot ? botKey(initialBot) : '')
  const [toId, setTo] = useState('')
  const [kind, setKind] = useState<Delivery['kind']>('question')
  const [autoReturn, setAutoReturn] = useState(true)
  const [text, setText] = useState('')
  const [messages, setMessages] = useState<ForwardedText[]>([])
  const [messageId, setMessageId] = useState('')
  const [localHistory, setHistory] = useState<Delivery[]>([])
  const [hostHistory, setHostHistory] = useState<Record<string, Delivery[]>>({})
  const sources = JSON.stringify([...new Set(bots.map(bot => bot.environmentId))].sort())
  useEffect(() => {
    const ids: string[] = JSON.parse(sources)
    let live = true
    let generation = 0
    setHostHistory({})
    const refresh = () => {
      const current = ++generation
      for (const id of ids) {
        void hostDeliveryHistory(id).then(items => {
          if (live && generation === current) setHostHistory(old => ({ ...old, [id]: items }))
        }).catch(() => { /* Do not erase receipts on transient failures or older hosts. */ })
      }
    }
    refresh()
    const timer = window.setInterval(refresh, 8000)
    window.addEventListener(RETURN_EVENT, refresh)
    return () => {
      live = false
      window.clearInterval(timer)
      window.removeEventListener(RETURN_EVENT, refresh)
    }
  }, [sources])
  const [selected, select] = useState<{ item: Delivery; state: DeliveryState }>()
  const [progress, setProgress] = useState('')
  const busy = Boolean(progress)
  const lock = useRef(false)
  const activeReceipt = useRef<HTMLElement>(null)
  useEffect(() => {
    if (!busy && selected) activeReceipt.current?.scrollIntoView?.({ block: 'nearest' })
  }, [busy, selected])
  const available = bots.filter(bot => !bot.paused)
  const from = available.find(bot => botKey(bot) === fromId)
  const targets = available.filter(bot => from && bot.environmentId !== from.environmentId)
  const to = targets.find(bot => botKey(bot) === toId)
  const [mode, setMode] = useState<Awaited<ReturnType<typeof transferMode>>>()
  useEffect(() => {
    setMode(undefined)
    if (!autoReturn || !fromId || !toId) return
    let active = true
    // Keys bind the probe to both exact homes. Refreshes of the Bot directory
    // must not issue new probes for an unchanged draft.
    void transferMode(JSON.parse(fromId), JSON.parse(toId), kind)
      .then(result => { if (active) setMode(result) }).catch(() => {})
    return () => { active = false }
  }, [autoReturn, fromId, toId, kind])
  const onlyTarget = targets.length === 1 ? botKey(targets[0]) : ''
  // A disappearing Bot must never move an already addressed draft to a different machine.
  useEffect(() => {
    if (initialBot && fromId === botKey(initialBot) && !toId && onlyTarget) setTo(onlyTarget)
  }, [initialBot, fromId, toId, onlyTarget])
  const message = messages.find(m => m.id === messageId)
  const canSend = Boolean(from && to && (!messageId || message) && (text.trim() || message) && !busy)
  const stopped = zh
    ? { interrupted: '接收方执行中断', cancelled: '接收方已取消', error: '接收方执行失败' }
    : { interrupted: 'Destination run interrupted', cancelled: 'Destination run cancelled', error: 'Destination run failed' }
  const labels = zh
    ? { queued: '答复正在送回来源话题', detached: 'Bot 话题已变更，转交已停止', revoked: '设备连接授权已失效', failed: '协作未完成，请查看话题', question: '提问', handoff: '委派任务', unconfirmed: '尚未确认送达，请核对目标话题', received: '目标已收到，尚未确认回复', incomplete: '本轮没有可转交的完整答复', answered: '已收到答复', returned: '来源话题已收到答复' }
    : { queued: 'Reply queued for the source topic', detached: 'Bot topic changed', revoked: 'Device link revoked', failed: 'Transfer failed. Check the topic.', question: 'Question', handoff: 'Delegate task', unconfirmed: 'Delivery unconfirmed. Check the destination topic.', received: 'Received, awaiting a reply', incomplete: 'No complete reply for this turn', answered: 'Reply received', returned: 'Reply delivered to the source topic' }

  useEffect(() => {
    const refresh = () => {
      try { setHistory(deliveryHistory()) } catch {
        notifyError(zh ? '无法读取本机的转交记录。' : 'Cannot read local transfer history.')
      }
    }
    refresh()
    window.addEventListener('storage', refresh)
    window.addEventListener(RETURN_EVENT, refresh)
    return () => {
      window.removeEventListener('storage', refresh)
      window.removeEventListener(RETURN_EVENT, refresh)
    }
  }, [zh])

  async function run(action: () => Promise<void>, error: string, status = zh ? '正在核对…' : 'Checking…') {
    if (lock.current) return
    lock.current = true
    setProgress(status)
    try { await action() } catch { notifyError(error) } finally {
      lock.current = false
      setProgress('')
    }
  }

  const receiptKey = (item: Delivery) => JSON.stringify([item.from.environmentId, item.request])
  const receipts = new Map(localHistory.map(item => [receiptKey(item), item]))
  for (const item of Object.values(hostHistory).flat()) receipts.set(receiptKey(item), item)
  const history = [...receipts.values()].sort((a, b) => b.created - a.created)
  const reviewing = selected && receipts.has(receiptKey(selected.item))
  const inspect = async (item: Delivery) => {
    if (!item.hostStatus) {
      select({ item, state: await inspectDelivery(item) })
      return
    }
    const hostStatus = await readHostStatus(item)
    const updated = { ...item, hostStatus }
    const source = item.from.environmentId
    setHostHistory(old => ({
      ...old, [source]: [updated, ...(old[source] ?? []).filter(row => row.request !== item.request)],
    }))
    select({ item: updated, state: hostState(hostStatus) })
  }
  const deliveryError = zh
    ? '未能确认投递。若已有转交记录，请先核对回执，避免重复发送。'
    : 'Could not confirm delivery. Check the receipt before sending again.'
  const readError = zh
    ? '无法核对主话题，请检查设备连接、Bot 状态和访问权限。'
    : 'Cannot verify the topic. Check connections, Bot status and access.'

  return <section className="dw-transfer">
    {!reviewing && (!fromId && new Set(available.map(b => b.environmentId)).size < 2
      ? <p role="status" className="dw-transfer-empty">
        <UserRound size={22} aria-hidden="true" />
        {zh ? '请在两台在线设备上各启用一个有主话题的 Bot。'
          : 'Connect two devices with active Bots and existing home topics.'}
      </p>
      : <>
        {((fromId && !from) || (toId && !to)) && <p role="status" className={noteStyle}>
          {zh ? '所选 Bot 暂不可用，请等待重连或重新选择。' : 'Selected Bot unavailable. Wait for reconnection or choose again.'}
        </p>}
        <div className="dw-endpoints">
          <div>
            <div className="dw-party">
              {from ? <DeviceBotAvatar bot={from} size={22} /> : <UserRound size={16} aria-hidden="true" />}
              {zh ? '来源 Bot' : 'From'}
            </div>
            <Select ariaLabel={zh ? '来源 Bot' : 'Source Bot'} placeholder={zh ? '选择来源 Bot' : 'Choose source Bot'}
              value={from ? fromId : ''} options={options(available)} disabled={busy}
              onChange={v => { setFrom(v); setTo(''); setMessages([]); setMessageId(''); setText('') }} />
          </div>
          <ArrowRight size={18} aria-hidden="true" />
          <div>
            <div className="dw-party">
              {to ? <DeviceBotAvatar bot={to} size={22} /> : <UserRound size={16} aria-hidden="true" />}
              {zh ? '接收 Bot' : 'To'}
            </div>
            <Select ariaLabel={zh ? '接收 Bot' : 'Destination Bot'} placeholder={zh ? '选择另一台设备的 Bot' : 'Choose destination Bot'}
              value={to ? toId : ''} options={options(targets)} disabled={busy} onChange={setTo} />
          </div>
        </div>
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="dw-types" role="group" aria-label={zh ? '转交类型' : 'Transfer type'}>
            <button type="button" aria-pressed={kind === 'question'} disabled={busy} onClick={() => setKind('question')}>
              <CircleHelp size={14} aria-hidden="true" />{labels.question}
            </button>
            <button type="button" aria-pressed={kind === 'handoff'} disabled={busy} onClick={() => setKind('handoff')}>
              <ClipboardList size={14} aria-hidden="true" />{labels.handoff}
            </button>
          </div>
          <Button variant="ghost" size="sm" disabled={busy || !from} onClick={() => from && void run(async () => {
            const recent = await recentBotText(from)
            // Refreshing the picker must not replace a quoted revision with edited text.
            setMessages(message ? [message, ...recent.filter(m => m.id !== message.id)] : recent)
            if (!recent.length) notifyError(zh ? '近期没有可引用的文字。' : 'No recent text to quote.')
          }, readError)}><Quote size={13} />{zh ? '从来源话题引用' : 'Quote from source'}</Button>
        </div>
        {messages.length > 0 && from && <div className="grid min-w-0 gap-2">
          <Select ariaLabel={zh ? '选择原文' : 'Select message'} value={messageId} disabled={busy} onChange={setMessageId}
            options={[{ value: '', label: zh ? '不引用原文' : 'No quote' }, ...messages.map(m => ({
              value: m.id, label: (m.role === 'assistant' ? from.name : zh ? '你' : 'You') + ' · ' + m.content.slice(0, 65),
            }))]} />
          {message && <blockquote className={previewStyle}>{message.content}</blockquote>}
        </div>}
        <TextArea aria-label={zh ? '转交内容' : 'Message'} rows={5} maxRows={9} disabled={busy}
          value={text} onChange={setText} placeholder={kind === 'question'
            ? (zh ? '想问对方什么？' : 'What would you like to ask?')
            : (zh ? '描述任务、相关背景和期望的结果…' : 'Describe the task, context and expected result…')} />
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className={rowStyle}>
            <Toggle checked={autoReturn} disabled={busy} onChange={setAutoReturn}
              ariaLabel={zh ? '自动回传答复' : 'Automatically return replies'} />
            <span className={noteStyle}>{!autoReturn
              ? (zh ? '回传前由我确认' : 'Review before returning')
              : mode === 'linked'
                ? (zh ? '宿主自动回传，可关闭客户端' : 'Hosts return the reply even if you close this client')
                : mode === 'paired'
                  ? (zh ? '仅本次任务，24 小时内可后台回传' : 'Background return for this task only, up to 24 hours')
                  : mode === 'client'
                    ? (zh ? '本机在线时自动回传' : 'Auto-return while this client is online')
                    : (zh ? '答复自动回到来源话题' : 'Return replies automatically')}</span>
          </div>
          <Button variant="primary" disabled={!canSend} onClick={() => from && to && canSend && void run(async () => {
            const receipt = await forwardToBot({ from, to, kind, note: text, message, zh, autoReturn }, item => {
              setHistory(old => [item, ...old])
              select({ item, state: { phase: 'unconfirmed' } })
              setMessageId('')
              setText('')
            })
            await inspect(receipt)
          }, deliveryError, zh ? '正在协作，可以关闭工作台…' : 'Working. You can close the workbench.')}><Send size={13} />{zh ? '转交给接收方' : 'Forward to Bot'}</Button>
        </div>
      </>)}
    {busy && <p role="status" className={noteStyle}>{progress}</p>}
    {history.length > 0 && <div className="dw-history-bar">
      <h3 className="dw-history"><History size={15} />{zh ? '转交记录' : 'Transfer history'}</h3>
      {reviewing && <Button size="sm" disabled={busy} onClick={() => select(undefined)}>
        <Plus size={14} />{zh ? '新建转交' : 'New transfer'}
      </Button>}
    </div>}
    {history.map(item => {
      const source = bots.find(b => botKey(b) === botKey(item.from))
      const target = bots.find(b => botKey(b) === botKey(item.to))
      const reviewingItem = selected && receiptKey(selected.item) === receiptKey(item)
      const state = item.hostStatus
        ? hostState(item.hostStatus)
        : reviewingItem && source && target
        ? item.returned ? { phase: 'returned' as const } : selected.state
        : undefined
      return <article key={receiptKey(item)} ref={reviewingItem ? activeReceipt : null} className="dw-receipt">
        <div className="flex min-w-0 items-center gap-2 text-sm">
          {source && <DeviceBotAvatar bot={source} size={20} />}
          <span className="min-w-0 flex-1 [overflow-wrap:anywhere]">{source ? botLabel(source) : (zh ? '来源不可用' : 'Source unavailable')}</span>
          <ArrowRight size={13} />
          {target && <DeviceBotAvatar bot={target} size={20} />}
          <span className="min-w-0 flex-1 [overflow-wrap:anywhere]">{target ? botLabel(target) : (zh ? '接收方不可用' : 'Destination unavailable')}</span>
          <IconButton label={zh ? '核对回执' : 'Check receipt'} disabled={busy || !source || (!target && !item.hostStatus)}
            onClick={() => void run(() => inspect(item), readError)}><RefreshCw size={14} /></IconButton>
        </div>
        <p className={noteStyle}>
          {item.hostStatus && (zh ? '宿主后台 · ' : 'Host delivery · ')}
          {labels[item.kind]} · {new Date(item.created).toLocaleString(zh ? 'zh-CN' : 'en', { dateStyle: 'medium', timeStyle: 'short' })}
          <span className="ml-2 font-mono" title={item.request}>#{item.request.slice(0, 8)}</span>
        </p>
        {item.stopped && <p role="status" className={noteStyle}>{stopped[item.stopped]}</p>}
        {!state && item.returned && <p className={noteStyle}>{labels.returned}</p>}
        {!state && item.pendingReturn && <p className={noteStyle}>
          {zh ? '本次转交需要保持客户端在线才能自动回传' : 'Keep this client online to return the reply.'}
        </p>}
        {state && !item.stopped && !busy && <p role="status" className="text-xs font-medium text-[var(--accent)]">
          {state.phase === 'stopped' ? stopped[state.reason] : labels[state.phase]}
        </p>}
        {state?.phase === 'answered' && !item.stopped && target && <>
          <details>
            <summary className={noteStyle}>{zh ? '查看将一并回传的原文' : 'View original text included with the reply'}</summary>
            <blockquote className={previewStyle}>{state.original}</blockquote>
          </details>
          <blockquote className={previewStyle}>{state.answer.content}</blockquote>
          <p className={noteStyle}>{zh
            ? `将回传原文与完整答复（合计 ${state.original.length + state.answer.content.length} 字符），并启动来源 Bot 的一轮回复。`
            : `The original text and full reply (${state.original.length + state.answer.content.length} characters) will start a turn on the source Bot.`}</p>
          <div className="flex justify-end">
            <Button variant="primary" disabled={busy || target.paused || source?.paused}
              onClick={() => void run(async () => {
                await returnToBot(item, target, state, zh)
                await inspect(item)
              }, deliveryError, zh ? '正在回传答复…' : 'Returning the reply…')}>{zh ? '确认将答复转交给来源 Bot' : 'Forward this reply to the source Bot'}</Button>
          </div>
        </>}
        <div className={rowStyle}>
          {target && <Button size="sm" onClick={() => onOpen(target.environmentId, target.homeConversationId)}>
            {zh ? '接收话题' : 'Destination topic'}</Button>}
          {source && <Button size="sm" onClick={() => onOpen(source.environmentId, source.homeConversationId)}>
            {zh ? '来源话题' : 'Source topic'}</Button>}
          {!item.hostStatus && <div className="ml-auto">
            <Button size="sm" variant="ghost" disabled={busy} onClick={() => void run(async () => {
              forgetDelivery(item)
              setHistory(old => old.filter(entry => entry.request !== item.request))
            }, zh ? '无法移除本机记录。' : 'Could not remove the local receipt.')}>
              {zh ? '移除本机记录' : 'Forget receipt'}</Button>
          </div>}
        </div>
      </article>
    })}
  </section>
}
