import type { DeviceDirectory } from '../devices/DeviceWorkbenchData'
import { invokeOnEnvironment, sha256Base64Url, transferBaseUrl } from '../../environment-runtime/public/index'
import type { BotSummary } from '../../api/botContracts'
import type { ChatMessage, Conversation } from '../types'

export type BotEndpoint = { environmentId: string; id: string; homeConversationId: string }
export type DeviceBot = BotEndpoint & { environmentLabel: string; name: string; paused?: boolean; avatar?: unknown; color?: string | null }
export type ForwardedText = Pick<ChatMessage, 'id' | 'role' | 'content'>

export function workbenchBots(devices: readonly DeviceDirectory[]): DeviceBot[] {
  return devices.flatMap(device => device.ready
    ? (device.snapshot?.bots ?? []).flatMap(bot => bot.homeConversationId ? [{
        environmentId: device.environmentId, environmentLabel: device.label,
        id: bot.id, name: bot.name, avatar: bot.avatar, color: bot.color, homeConversationId: bot.homeConversationId, paused: bot.paused,
      }] : [])
    : [])
}

type HostStatus = 'unconfirmed' | 'pending' | 'queued' | 'delivered' | 'detached' | 'revoked' | 'failed'
type Stopped = 'interrupted' | 'cancelled' | 'error'

export interface Delivery {
  request: string
  response: string
  from: BotEndpoint
  to: BotEndpoint
  kind: 'question' | 'handoff'
  created: number
  autoReturn?: boolean
  pendingReturn?: { fingerprint: string; zh: boolean }
  hostStatus?: HostStatus
  returned?: boolean
  stopped?: Stopped
}

export type DeliveryState =
  | { phase: 'queued' | 'detached' | 'revoked' | 'failed' }
  | { phase: 'unconfirmed' | 'received' | 'incomplete' | 'returned' }
  | { phase: 'stopped'; reason: Stopped; original: string }
  | { phase: 'answered'; original: string; answer: ForwardedText }

export const TRANSFER_PREFIX = 'kivio:bot-transfer:1:'
const address = ({ environmentId, id, homeConversationId }: BotEndpoint) => ({ environmentId, id, homeConversationId })
export const botKey = (bot: BotEndpoint) => JSON.stringify(address(bot))
export const botLabel = (bot: DeviceBot) => bot.environmentLabel + ' · ' + bot.name
const bound = (bot: BotEndpoint) => bot && [bot.environmentId, bot.id, bot.homeConversationId].every(value => typeof value === 'string' && value.length > 0)

// Only save correlation IDs before dispatch. The two hosts own message text and execution.
// A separate key per delivery avoids overwriting concurrent submissions in another tab.
export function deliveryHistory(): Delivery[] {
  const entries: Delivery[] = []
  const corruptKeys: string[] = []
  let count = 0
  try {
    count = localStorage.length
  } catch {
    return []
  }
  for (let i = 0; i < count; i++) {
    let key: string | null = null
    let raw: string | null = null
    try {
      key = localStorage.key(i)
      if (!key?.startsWith(TRANSFER_PREFIX)) continue
      raw = localStorage.getItem(key)
    } catch {
      continue
    }
    if (!raw) continue
    try {
      const item: Delivery = JSON.parse(raw)
      if (item && key === TRANSFER_PREFIX + item.request && typeof item.response === 'string'
        && bound(item.from) && bound(item.to) && item.from.environmentId !== item.to.environmentId
        && (item.kind === 'question' || item.kind === 'handoff') && Number.isFinite(item.created)) entries.push(item)
      else corruptKeys.push(key)
    } catch {
      /* A damaged receipt cannot authorize a send. */
      corruptKeys.push(key)
    }
  }
  for (const key of corruptKeys) {
    try { localStorage.removeItem(key) } catch { /* ignore storage removal errors */ }
  }
  return entries.sort((a, b) => b.created - a.created)
}

export function forgetDelivery(item: Delivery) {
  try { localStorage.removeItem(TRANSFER_PREFIX + item.request) } catch { /* ignore storage removal errors */ }
  if (item.pendingReturn) void plan(item, 'finish').catch(() => {})
  window.dispatchEvent(new Event(RETURN_EVENT))
}

type WindowResult = {
  success: boolean
  conversation: Pick<Conversation, 'id' | 'bot_id' | 'botId' | 'archived' | 'messages'>
  history_start?: number
  history_gap?: { start: number; end: number }
}

async function readHome(bot: BotEndpoint, anchorMessageId?: string) {
  const { conversation, success, history_start, history_gap } = await invokeOnEnvironment<WindowResult>(
    bot.environmentId, 'chat_get_conversation_window',
    { conversationId: bot.homeConversationId, anchorMessageId, deferToolResults: true, markViewed: false },
  )
  if (!success || conversation.id !== bot.homeConversationId || conversation.archived
    || (conversation.bot_id ?? conversation.botId) !== bot.id) throw new Error('Bot topic changed')
  // A paged history may include the latest messages after a gap. Never attribute a
  // later turn to a request at the end of the earlier page.
  const messages = conversation.messages
  if (anchorMessageId && history_gap) {
    const boundary = history_gap.start - (history_start ?? 0)
    if (messages.findIndex(m => m.id === anchorMessageId) < boundary) return messages.slice(0, boundary)
  }
  return messages
}

async function validateBot(bot: BotEndpoint) {
  const result = await invokeOnEnvironment<{ bots: BotSummary[] }>(bot.environmentId, 'bots_get_snapshot', {})
  const current = result.bots.find(b => b.id === bot.id)
  if (!current || current.paused || current.homeConversationId !== bot.homeConversationId) {
    throw new Error('Bot unavailable')
  }
}

function publicText(m: ChatMessage): boolean {
  return Boolean(m.content?.trim() && !m.irc_message && !m.ircMessage && !m.botDirectMessage && !m.bot_direct_message
    && !m.degraded && !m.id.startsWith('subagent-result-') && !m.delegation_task_id
    && (m.stream_outcome ?? m.streamOutcome ?? 'completed') === 'completed')
}

const textOf = ({ id, role, content }: ChatMessage): ForwardedText => ({ id, role, content })

export async function recentBotText(bot: DeviceBot) {
  return (await readHome(bot)).filter(publicText).map(textOf).reverse()
}

const messageId = (commandId: string) => 'msg_' + commandId
const findRequest = (messages: ChatMessage[], id: string) => messages.findIndex(m => m.id === messageId(id) && m.role === 'user')

type HostRecord = {
  requestId: string; botId: string; homeConversationId: string; environmentId: string
  toBotId: string; toHomeConversationId: string; purpose: Delivery['kind']; createdAt: number
  status: HostStatus; replyMessageId: string
}

function hostRequest<T>(source: string, input: Record<string, unknown>, commandId?: string) {
  return invokeOnEnvironment<T>(source, 'bots_transfer_host', { input }, commandId)
}

function route(item: Pick<Delivery, 'request' | 'from' | 'to' | 'kind'>) {
  return {
    requestId: item.request, botId: item.from.id, homeConversationId: item.from.homeConversationId,
    environmentId: item.to.environmentId, toBotId: item.to.id, toHomeConversationId: item.to.homeConversationId,
    purpose: item.kind,
  }
}

async function backgroundRoute(item: Pick<Delivery, 'request' | 'from' | 'to' | 'kind'>) {
  const baseUrl = transferBaseUrl(item.to.environmentId)
  const { status, sourceEnvironmentId, sourceKey } = await hostRequest<{
    status: string; sourceEnvironmentId?: string; sourceKey?: string
  }>(item.from.environmentId, { action: 'check', ...route(item), baseUrl })
  if (status === 'available') return { kind: 'linked' } as const
  if (status === 'unavailable') return null
  if (status === 'paired' && baseUrl && sourceEnvironmentId === item.from.environmentId && sourceKey) {
    return { kind: 'paired', baseUrl, sourceEnvironmentId, sourceKey } as const
  }
  throw new Error('Unknown transfer route')
}

export async function transferMode(from: BotEndpoint, to: BotEndpoint, kind: Delivery['kind']) {
  const route = await backgroundRoute({ request: crypto.randomUUID(), from, to, kind })
  return route?.kind ?? 'client'
}

export async function hostDeliveryHistory(environmentId: string): Promise<Delivery[]> {
  const { items } = await hostRequest<{ items: HostRecord[] }>(environmentId, { action: 'list' })
  return items.map(row => ({
    request: row.requestId, response: row.replyMessageId, kind: row.purpose, created: row.createdAt,
    from: { environmentId, id: row.botId, homeConversationId: row.homeConversationId },
    to: { environmentId: row.environmentId, id: row.toBotId, homeConversationId: row.toHomeConversationId },
    hostStatus: row.status, autoReturn: true,
  }))
}

export async function readHostStatus(item: Delivery): Promise<HostStatus> {
  const { status } = await hostRequest<HostRecord>(item.from.environmentId, { action: 'status', ...route(item) })
  return status
}

export function hostState(status: HostStatus): DeliveryState {
  if (status === 'delivered') return { phase: 'returned' }
  if (status === 'pending') return { phase: 'received' }
  return { phase: status }
}

export async function inspectDelivery(item: Delivery): Promise<DeliveryState> {
  if (item.hostStatus) return hostState(await readHostStatus(item))
  const origin = await readHome(item.from, messageId(item.response))
  if (findRequest(origin, item.response) >= 0) return { phase: 'returned' }
  const messages = await readHome(item.to, messageId(item.request))
  const index = findRequest(messages, item.request)
  if (index < 0) return { phase: 'unconfirmed' }
  const answer = messages[index + 1]
  const request = messages[index]!
  if (!answer) return { phase: (request.stream_outcome ?? request.streamOutcome) ? 'incomplete' : 'received' }
  if (answer.role !== 'assistant' || (answer.group_id ?? answer.groupId) !== (request.group_id ?? request.groupId)) {
    return { phase: 'incomplete' }
  }
  // A missing page or a partial stream is not evidence of failure. Only a
  // terminal outcome on the assistant turn paired with this request is final.
  const outcome = answer.stream_outcome ?? answer.streamOutcome
  if (outcome === 'interrupted' || outcome === 'cancelled' || outcome === 'error') {
    return { phase: 'stopped', reason: outcome, original: request.content }
  }
  if (!publicText(answer) || outcome !== 'completed') return { phase: 'incomplete' }
  return { phase: 'answered', original: request.content, answer: textOf(answer) }
}

function quote(text: string) {
  return text.trim().split(/\r\n?|\n/).map(line => '> ' + line).join('\n')
}

async function send(bot: BotEndpoint, commandId: string, content: string) {
  const result = await invokeOnEnvironment<WindowResult>(bot.environmentId, 'chat_send_message', {
    conversationId: bot.homeConversationId, content, attachments: [], textAttachments: [],
    userMessageId: messageId(commandId),
  }, commandId)
  if (!result.success || result.conversation?.id !== bot.homeConversationId
    || findRequest(result.conversation.messages, commandId) < 0) throw new Error('Delivery not confirmed')
}

export async function forwardToBot(input: {
  from: DeviceBot; to: DeviceBot; kind: Delivery['kind']; note: string; message?: ForwardedText; zh: boolean; autoReturn?: boolean
}, saved: (item: Delivery) => void) {
  const { from, to, kind, message, zh } = input
  if (from.environmentId === to.environmentId || (!message && !input.note.trim())) throw new Error('Invalid transfer')
  const [source] = await Promise.all([readHome(from, message?.id), readHome(to), validateBot(from), validateBot(to)])
  if (message && !source.some(m => m.id === message.id && m.role === message.role && m.content === message.content && publicText(m))) {
    throw new Error('Forwarded text changed')
  }
  const item: Delivery = {
    request: crypto.randomUUID(), response: crypto.randomUUID(), created: Date.now(),
    from: address(from), to: address(to), kind, autoReturn: input.autoReturn ?? true,
  }
  const action = kind === 'handoff' ? (zh ? '委派任务' : 'Task') : (zh ? '提问' : 'Question')
  const header = zh ? '用户转交 · ' + action + ' · 请在此话题直接答复' : 'User forwarded · ' + action + ' · Reply in this topic'
  const body = [
    header + ' · #' + item.request.slice(0, 8), quote(botLabel(from)), input.note.trim() ? quote(input.note) : '',
    message ? (zh ? '引用原文' : 'Quoted text') + ' · ' + message.role + '\n' + quote(message.content) : '',
  ].filter(Boolean).join('\n\n')
  if (item.autoReturn) {
    // A positive route probe is the only hand-off point. Once submitted,
    // even a lost response must never trigger a second, client-side send.
    const owner = from.environmentId
    const background = await backgroundRoute(item)
    if (background) {
      if (new TextEncoder().encode(body).length > 32 * 1024) throw new Error('Transfer exceeds 32 KiB')
      // A direct connection introduces only this exact task. The destination
      // cannot release the staged text until the source signs its first poll.
      let paired
      if (background.kind === 'paired') {
        const { baseUrl, sourceEnvironmentId, sourceKey } = background
        const { targetKey, proof } = await hostRequest<{ targetKey: string; proof: string }>(to.environmentId, {
          action: 'prepare', ...route(item), body, sourceEnvironmentId, sourceKey, baseUrl,
        }, crypto.randomUUID())
        if (!targetKey || !proof) throw new Error('Missing task authorization')
        paired = { baseUrl, targetKey, proof }
      }
      const receipt: Delivery = { ...item, hostStatus: 'unconfirmed' }
      // The source host is authoritative. This pointer only bridges a lost
      // response until its list can be read, and contains no message text.
      try { localStorage.setItem(TRANSFER_PREFIX + item.request, JSON.stringify(receipt)) } catch { /* Host owns recovery. */ }
      saved(receipt)
      try {
        await hostRequest(owner, { action: 'send', ...route(item), body, paired }, item.request)
      } catch (error) {
        const confirmed = await inspectDelivery(receipt)
        if (confirmed.phase === 'unconfirmed') throw error
      } finally {
        window.dispatchEvent(new Event(RETURN_EVENT))
      }
      return receipt
    }
    item.pendingReturn = { zh, fingerprint: await fingerprint(item, body, zh) }
    if (!await plan(item, 'prepare')) throw new Error('Conflicting return plan')
  }
  try {
    localStorage.setItem(TRANSFER_PREFIX + item.request, JSON.stringify(item))
  } catch (error) {
    if (item.pendingReturn) void plan(item, 'finish').catch(() => {})
    throw error
  }
  saved(item)
  try {
    await send(item.to, item.request, body)
  } catch (error) {
    // Never repeat the request. The original response might already be on the host.
    if (!item.autoReturn) throw error
    const state = await inspectDelivery(item)
    if (state.phase !== 'answered' && state.phase !== 'returned' && state.phase !== 'stopped') throw error
  } finally {
    if (item.pendingReturn) window.dispatchEvent(new Event(RETURN_EVENT))
  }
  if (item.pendingReturn) await resumeReturn(item, to)
  return item
}

export const RETURN_EVENT = 'kivio:bot-transfer-change'

function fingerprint(item: Delivery, body: string, zh: boolean) {
  return sha256Base64Url(JSON.stringify([
    'workbench-return-v1', item.request, item.response, botKey(item.from), botKey(item.to),
    item.kind, item.created, zh, body,
  ]))
}

function plan(item: Delivery, action: 'prepare' | 'check' | 'finish') {
  return invokeOnEnvironment<boolean>(item.from.environmentId, 'bots_transfer_return', {
    action, botId: item.from.id, homeConversationId: item.from.homeConversationId,
    requestId: item.request, fingerprint: item.pendingReturn?.fingerprint,
  })
}

// A receipt in localStorage is never authority to write. Only the source host
// can confirm a pending return and only the destination can supply its text.
function stillPending(item: Delivery) {
  const key = TRANSFER_PREFIX + item.request
  let raw: string | null = null
  try {
    raw = localStorage.getItem(key)
  } catch {
    return false
  }
  if (!raw) return false
  try {
    const stored = JSON.parse(raw) as Delivery | null
    if (!stored || typeof stored !== 'object' || !bound(stored.from) || !bound(stored.to)) {
      try { localStorage.removeItem(key) } catch { /* ignore storage removal errors */ }
      return false
    }
    return stored.autoReturn === true && stored.pendingReturn?.fingerprint === item.pendingReturn?.fingerprint
      && stored.response === item.response && stored.request === item.request
      && botKey(stored.from) === botKey(item.from) && botKey(stored.to) === botKey(item.to)
  } catch {
    try { localStorage.removeItem(key) } catch { /* ignore storage removal errors */ }
    return false
  }
}

async function finish(item: Delivery, stopped?: Stopped) {
  if (!item.pendingReturn || !stillPending(item)) return
  await plan(item, 'finish')
  if (!stillPending(item)) return
  try {
    localStorage.setItem(TRANSFER_PREFIX + item.request, JSON.stringify({ ...item, pendingReturn: undefined, returned: !stopped, stopped }))
  } catch { /* ignore storage quota/private mode errors after host finish succeeded */ }
  window.dispatchEvent(new Event(RETURN_EVENT))
}

const returning = new Map<string, Promise<void>>()
function exclusive(item: Delivery, run: () => Promise<void>) {
  const existing = returning.get(item.request)
  if (existing) return existing
  const result = navigator.locks
    ? navigator.locks.request('kivio:bot-return:' + item.request, run).then(() => {}) : run()
  returning.set(item.request, result)
  return result.finally(() => returning.delete(item.request))
}

export function resumeReturn(item: Delivery, target: DeviceBot) {
  return exclusive(item, async () => {
    const pending = item.pendingReturn
    if (item.hostStatus || !pending || typeof pending.zh !== 'boolean' || !item.autoReturn || !stillPending(item)
      || botKey(target) !== botKey(item.to)) return
    const state = await inspectDelivery(item)
    if (state.phase === 'returned') return finish(item)
    if (state.phase !== 'answered' && state.phase !== 'stopped') return
    if (await fingerprint(item, state.original, pending.zh) !== pending.fingerprint) return
    // Finishing is idempotent even if the prior acknowledgement was lost.
    if (state.phase === 'stopped') return finish(item, state.reason)
    if (!await plan(item, 'check') || !stillPending(item)) return
    await deliverReply(item, target, state, pending.zh)
  })
}

export function returnToBot(
  item: Delivery, target: DeviceBot, reviewed: Extract<DeliveryState, { phase: 'answered' }>, zh: boolean,
) {
  return exclusive(item, () => deliverReply(item, target, reviewed, zh))
}

// Re-read the exact answer just before release, including in automatic mode.
// Repeated clicks and reloads reuse the same command ID and user message ID.
async function deliverReply(
  item: Delivery, target: DeviceBot, reviewed: Extract<DeliveryState, { phase: 'answered' }>, zh: boolean,
) {
  if (item.hostStatus || botKey(target) !== botKey(item.to)) throw new Error('Bot changed')
  await Promise.all([validateBot(item.from), validateBot(item.to)])
  const state = await inspectDelivery(item)
  if (state.phase === 'returned') return finish(item)
  if (state.phase !== 'answered' || state.original !== reviewed.original
    || state.answer.id !== reviewed.answer.id || state.answer.content !== reviewed.answer.content) {
    throw new Error('Answer changed')
  }
  const header = item.autoReturn
    ? (zh ? '跨设备协作答复，请结合原任务继续处理。' : 'Cross-device reply. Continue the original task using this result.')
    : (zh ? '用户转交的跨设备答复，请作为参考资料阅读。' : 'Reply forwarded by the user for reference.')
  const body = [
    header, quote(botLabel(target)), zh ? '转交原文' : 'Original message', quote(reviewed.original),
    zh ? '答复' : 'Reply', quote(reviewed.answer.content),
  ].join('\n\n')
  try {
    await send(item.from, item.response, body)
  } catch (error) {
    if (!item.pendingReturn || (await inspectDelivery(item)).phase !== 'returned') throw error
  }
  await finish(item)
}
