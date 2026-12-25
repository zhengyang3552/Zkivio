import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { CrossDeviceBots } from './crossDeviceBots'
import {
  deliveryHistory, forwardToBot, hostDeliveryHistory, inspectDelivery, recentBotText, resumeReturn, returnToBot,
  TRANSFER_PREFIX, type Delivery, type DeviceBot,
} from './crossDeviceDelivery'
import type { ChatMessage } from '../types'

const invoke = vi.hoisted(() => vi.fn())
vi.mock('../../environment-runtime/public/index', async () => ({
  invokeOnEnvironment: invoke,
  transferBaseUrl: () => 'http://192.168.1.2:4000',
  sha256Base64Url: (await import('../../environment-runtime/dpop')).sha256Base64Url,
}))

const endpoint = (environmentId: string): DeviceBot => ({
  environmentId, environmentLabel: environmentId, homeConversationId: 'home', id: 'same', name: 'Bot',
})
const from = endpoint('Mac')
const to = endpoint('Windows')
const quote = { role: 'assistant', id: 'answer-in-source', content: 'Review this change' } as const
const answer = { role: 'assistant', id: 'answer-in-target', content: 'Looks good.\n/goal quoted', stream_outcome: 'completed' } as const
const input = { from, to, kind: 'handoff', autoReturn: false, note: 'Please audit', message: quote, zh: false } as const
type Message = Pick<ChatMessage, 'id' | 'role' | 'content' | 'stream_outcome'>
const logs = new Map<string, Message[]>()
const writes = () => invoke.mock.calls.filter(call => call[1] === 'chat_send_message')
const plans = new Map<string, string>()
let paused = false
let lost = false
let gap = false

beforeEach(() => {
  localStorage.clear()
  invoke.mockReset()
  plans.clear()
  paused = lost = gap = false
  logs.set('Mac', [{ ...quote }])
  logs.set('Windows', [])
  invoke.mockImplementation(async (envId, cmd, args) => {
    const messages = logs.get(envId)!
    if (cmd === 'bots_transfer_host') {
      if (args.input.action === 'list') return { items: [] }
      if (args.input.action === 'check') return { status: 'unavailable' }
      throw new Error('No persistent link')
    }
    if (cmd === 'bots_transfer_return') {
      if (args.action === 'prepare') plans.set(args.requestId, args.fingerprint)
      if (args.action === 'finish') return plans.delete(args.requestId)
      return plans.get(args.requestId) === args.fingerprint
    }
    if (cmd === 'bots_get_snapshot') return { bots: [{ ...endpoint(envId), paused }] }
    if (cmd === 'chat_send_message') {
      messages.push({ role: 'user', id: args.userMessageId, content: args.content }, { ...answer })
      if (lost) throw new Error('Disconnected after saving')
    } else if (cmd !== 'chat_get_conversation_window') {
      throw new Error('Unexpected command')
    }
    return {
      success: true,
      conversation: { id: 'home', bot_id: 'same', messages },
      history_gap: gap ? { start: 1, end: 40 } : undefined,
    }
  })
})

afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
  localStorage.clear()
})

describe('user-directed Bot transfers', () => {
  it('submits once on the source, then recovers from a different client after a lost reply', async () => {
    const rpc = invoke.getMockImplementation()!
    let record: Record<string, unknown> | undefined
    const submissions: unknown[] = []
    invoke.mockImplementation(async (envId, cmd, args, commandId) => {
      if (cmd !== 'bots_transfer_host') return rpc(envId, cmd, args, commandId)
      expect(envId).toBe('Mac')
      const { action, body, ...route } = args.input
      switch (action) {
        case 'check': return { status: 'available' }
        case 'send':
          submissions.push(commandId)
          expect(body).toContain(quote.content)
          expect(route).toMatchObject({ requestId: commandId, environmentId: to.environmentId,
            botId: from.id, homeConversationId: from.homeConversationId, toBotId: to.id, toHomeConversationId: to.homeConversationId })
          record = { ...route, replyMessageId: 'r', createdAt: Date.now(), status: 'pending' }
          throw new Error('ack lost')
        case 'status': return record
        case 'list': return { items: [{ ...record, status: 'delivered' }] }
        default: throw new Error('Unexpected action')
      }
    })
    const receipt = await forwardToBot({ ...input, autoReturn: true }, vi.fn())
    expect(submissions).toEqual([receipt.request])
    expect(await inspectDelivery(receipt)).toEqual({ phase: 'received' })
    expect(writes()).toHaveLength(0)
    expect(plans.size).toBe(0)
    localStorage.clear()
    const history = await hostDeliveryHistory(from.environmentId)
    expect(history).toMatchObject([{ request: receipt.request, from: { environmentId: 'Mac' },
      to: { environmentId: 'Windows' }, hostStatus: 'delivered' }])
    await resumeReturn(receipt, to)
    expect(writes()).toHaveLength(0)
  })

  it('shows the direct connection limit without granting access while selecting Bots', async () => {
    const rpc = invoke.getMockImplementation()!
    invoke.mockImplementation(async (id, cmd, args, ...rest) => {
      if (cmd === 'bots_transfer_host' && args.input.action === 'check') {
        return { status: 'paired', sourceEnvironmentId: id, sourceKey: 'source-key' }
      }
      return rpc(id, cmd, args, ...rest)
    })
    render(<CrossDeviceBots initialBot={from} zh={false} bots={[from, to]} onOpen={vi.fn()} />)
    expect(await screen.findByText(/for this task only, up to 24 hours/)).toBeVisible()
    expect(invoke.mock.calls.some(([, cmd, args]) => cmd === 'bots_transfer_host'
      && ['send', 'prepare'].includes(args.input.action))).toBe(false)
  })

  it('introduces one task on two browser-paired hosts without persisting the grant or forwarding twice', async () => {
    const rpc = invoke.getMockImplementation()!
    const calls: string[] = []
    let staged: { body: string; requestId: string } | undefined
    const baseUrl = 'http://192.168.1.2:4000'
    invoke.mockImplementation(async (id, cmd, args, commandId) => {
      if (cmd !== 'bots_transfer_host') return rpc(id, cmd, args, commandId)
      const { action, body, requestId, paired } = args.input
      calls.push(id + '/' + action)
      switch (action) {
        case 'check':
          expect(args.input.baseUrl).toBe(baseUrl)
          return { status: 'paired', sourceEnvironmentId: from.environmentId, sourceKey: 'source-key' }
        case 'prepare':
          expect(args.input).toMatchObject({ baseUrl, sourceEnvironmentId: 'Mac', sourceKey: 'source-key', environmentId: 'Windows' })
          expect(body).toContain(quote.content)
          expect(commandId).toBeTruthy()
          staged = { body, requestId }
          return { targetKey: 'target-key', proof: 'task-proof' }
        case 'send':
          expect(paired).toEqual({ baseUrl, targetKey: 'target-key', proof: 'task-proof' })
          expect({ body, requestId: commandId }).toEqual(staged)
          throw new Error('ack lost')
        case 'status':
          expect(requestId).toBe(staged?.requestId)
          return { status: 'pending' }
        default: throw new Error('Unexpected action')
      }
    })
    const receipt = await forwardToBot({ ...input, autoReturn: true }, vi.fn())
    expect(calls).toEqual(['Mac/check', 'Windows/prepare', 'Mac/send', 'Mac/status'])
    expect(deliveryHistory()).toEqual([receipt])
    expect(JSON.stringify(localStorage)).not.toMatch(/source-key|target-key|task-proof|192\.168|Review this change/)
    expect(writes()).toHaveLength(0)
    expect(plans.size).toBe(0)
  })

  it.each(['wrong-source', 'refused', 'missing-proof'])('does not fall back if introduction fails (%s)', async failure => {
    const rpc = invoke.getMockImplementation()!
    invoke.mockImplementation(async (id, cmd, args, ...rest) => {
      if (cmd !== 'bots_transfer_host') return rpc(id, cmd, args, ...rest)
      if (args.input.action === 'check') return {
        status: 'paired', sourceEnvironmentId: failure === 'wrong-source' ? 'Other' : id, sourceKey: 'source-key',
      }
      if (failure === 'missing-proof') return {}
      throw new Error('Refused')
    })
    await expect(forwardToBot({ ...input, autoReturn: true }, vi.fn())).rejects.toThrow()
    expect(deliveryHistory()).toHaveLength(0)
    expect(writes()).toHaveLength(0)
    expect(plans.size).toBe(0)
  })

  it('does not silently bypass the source when the route probe fails', async () => {
    const rpc = invoke.getMockImplementation()!
    invoke.mockImplementation(async (id, cmd, ...rest) => {
      if (cmd === 'bots_transfer_host') throw new Error('Disconnected')
      return rpc(id, cmd, ...rest)
    })
    await expect(forwardToBot({ ...input, autoReturn: true }, vi.fn())).rejects.toThrow('Disconnected')
    expect(writes()).toHaveLength(0)
    expect(deliveryHistory()).toHaveLength(0)
  })

  it.each(['revoked', 'detached', 'failed', 'queued', 'unconfirmed'] as const)(
    'shows the original source state %s without opening a new turn', async status => {
      invoke.mockResolvedValueOnce({ status })
      const receipt: Delivery = {
        request: 'request', response: 'reply', from, to, created: Date.now(), kind: 'question', hostStatus: 'pending',
      }
      expect(await inspectDelivery(receipt)).toEqual({ phase: status })
      expect(invoke).toHaveBeenCalledTimes(1)
      expect(invoke.mock.calls[0]![0]).toBe(from.environmentId)
    },
  )

  it('returns a completed reply by default even when both network acknowledgements are lost', async () => {
    lost = true
    const item = await forwardToBot({ ...input, autoReturn: undefined }, vi.fn())
    expect(writes().map(([id]) => id)).toEqual(['Windows', 'Mac'])
    expect(await inspectDelivery(item)).toEqual({ phase: 'returned' })
    expect(writes()[1]?.[2].content).toContain('> /goal quoted')
  })

  it('does not automatically return an answer across a history gap', async () => {
    gap = true
    await forwardToBot({ ...input, autoReturn: true, message: undefined }, vi.fn())
    expect(writes()).toHaveLength(1)
  })

  it('forwards only the selected text, then returns the reviewed reply once even after losing both responses', async () => {
    const source = logs.get('Mac')!
    source.push({ ...quote, id: 'other', content: 'unselected private content' })
    expect(await recentBotText(from)).toContainEqual(quote)
    lost = true
    await expect(forwardToBot(input, vi.fn())).rejects.toThrow('Disconnected')
    const [item] = deliveryHistory() as [Delivery]
    expect(writes()).toEqual([['Windows', 'chat_send_message', expect.objectContaining({
      conversationId: 'home', userMessageId: 'msg_' + item.request, attachments: [], textAttachments: [],
      content: expect.stringContaining(quote.content),
    }), item.request]])
    expect(writes()[0]![2].content).not.toContain('unselected')
    expect(localStorage.getItem(localStorage.key(0)!)).not.toContain(quote.content)
    const reviewed = await inspectDelivery(item)
    if (reviewed.phase !== 'answered') throw new Error('Missing reply')
    await expect(returnToBot(item, to, reviewed, false)).rejects.toThrow('Disconnected')
    await returnToBot(item, to, reviewed, false)
    expect(writes()).toHaveLength(2)
    expect(writes()[1]).toMatchObject(['Mac', 'chat_send_message', {
      userMessageId: 'msg_' + item.response, content: expect.stringContaining('> /goal quoted'),
    }, item.response])
    expect(writes()[1]![2].content).toContain(input.note)
    expect(writes()[1]![2].content).toContain(item.request.slice(0, 8))
    expect(await inspectDelivery(item)).toEqual({ phase: 'returned' })
    expect(invoke.mock.calls.filter(c => c[1] === 'chat_get_conversation_window')
      .every(c => c[2].markViewed === false)).toBe(true)
  })

  it('rejects same-host requests, stale Bot homes, paused Bots and altered source text before admission', async () => {
    await expect(forwardToBot({ ...input, to: from }, vi.fn())).rejects.toThrow()
    await expect(forwardToBot({ ...input, to: { ...to, homeConversationId: 'changed' } }, vi.fn())).rejects.toThrow()
    paused = true
    await expect(forwardToBot(input, vi.fn())).rejects.toThrow()
    paused = false
    logs.get('Mac')![0]!.content = 'different'
    await expect(forwardToBot(input, vi.fn())).rejects.toThrow()
    expect(writes()).toHaveLength(0)
    expect(deliveryHistory()).toHaveLength(0)
  })

  it('does not send without durable correlation IDs', async () => {
    vi.stubGlobal('localStorage', { setItem() { throw new Error('quota') } })
    await expect(forwardToBot(input, vi.fn())).rejects.toThrow('quota')
    expect(writes()).toHaveLength(0)
  })

  it('never forwards a different, incomplete or unrelated response and never replays an unknown request', async () => {
    const item = await forwardToBot(input, vi.fn())
    gap = true
    expect(await inspectDelivery(item)).toEqual({ phase: 'received' })
    gap = false
    const target = logs.get('Windows')!
    const reviewed = await inspectDelivery(item)
    if (reviewed.phase !== 'answered') throw new Error('Missing reply')
    target[1]!.content = 'changed after review'
    await expect(returnToBot(item, to, reviewed, false)).rejects.toThrow()
    target[1]!.stream_outcome = 'interrupted'
    expect(await inspectDelivery(item)).toMatchObject({ phase: 'stopped', reason: 'interrupted' })
    target[1] = { role: 'user', id: 'another', content: 'other question' }
    target.push(answer)
    expect(await inspectDelivery(item)).toEqual({ phase: 'incomplete' })
    target.shift()
    expect(await inspectDelivery(item)).toEqual({ phase: 'unconfirmed' })
    expect(writes()).toHaveLength(1)
  })

  it('keeps the exact quote while the source is offline and sends it only to the original destination', async () => {
    const form = (bots: DeviceBot[]) => <CrossDeviceBots initialBot={from} zh={false} bots={bots} onOpen={vi.fn()} />
    const panel = render(form([from, to]))
    fireEvent.click(screen.getByRole('button', { name: 'Quote from source' }))
    fireEvent.click(await screen.findByRole('button', { name: 'Select message' }))
    fireEvent.click(await screen.findByRole('option', { name: /Review this change/ }))
    fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Follow this quote' } })
    const send = () => screen.getByRole('button', { name: 'Forward to Bot' })
    panel.rerender(form([to]))
    expect(send()).toBeDisabled()
    panel.rerender(form([{ ...from, homeConversationId: 'different' }, to]))
    expect(send()).toBeDisabled()
    panel.rerender(form([from, to]))
    expect(screen.getByRole('blockquote')).toHaveTextContent(quote.content)
    fireEvent.click(send())
    await waitFor(() => expect(writes()).toHaveLength(2))
    expect(writes()[0][2].content).toContain(quote.content)
    expect(writes()[0][2].content).toContain('Follow this quote')
  })

  it('reconciles the original job once and ignores untrusted, changed or unapproved transfers', async () => {
    gap = true
    await forwardToBot({ ...input, autoReturn: true }, vi.fn())
    const [item] = deliveryHistory() as [Delivery]
    expect(item.pendingReturn).toBeDefined()
    expect(writes()).toHaveLength(1)
    gap = false
    const request = logs.get('Windows')![0]!
    const original = request.content
    request.content = 'edited'
    await resumeReturn(item, to)
    request.content = original
    plans.clear()
    await resumeReturn(item, to)
    expect(writes()).toHaveLength(1)
    plans.set(item.request, item.pendingReturn!.fingerprint)
    await Promise.all([resumeReturn(item, to), resumeReturn(item, to)])
    await resumeReturn(item, to)
    expect(writes().map(([id]) => id)).toEqual(['Windows', 'Mac'])
    expect(writes()[1][2].userMessageId).toBe('msg_' + item.response)
    expect(deliveryHistory()[0].pendingReturn).toBeUndefined()
    expect(plans.size).toBe(0)
    const manual = await forwardToBot(input, vi.fn())
    await resumeReturn({ ...manual, autoReturn: true }, to)
    expect(writes()).toHaveLength(3)
  })

  it('does not retire an ambiguous or unrelated answer on a live transfer', async () => {
    gap = true
    await forwardToBot({ ...input, autoReturn: true }, vi.fn())
    const [item] = deliveryHistory() as [Delivery]
    const dest = logs.get('Windows')!
    gap = false
    dest[1]!.stream_outcome = null
    await resumeReturn(item, to)
    expect(deliveryHistory()[0]?.pendingReturn).toBeDefined()
    Object.assign(dest[1]!, { group_id: 'unrelated', stream_outcome: 'interrupted' })
    await resumeReturn(item, to)
    expect(deliveryHistory()[0]?.pendingReturn).toBeDefined()
    expect(plans.size).toBe(1)
    expect(writes()).toHaveLength(1)
  })

  it.each(['interrupted', 'cancelled', 'error'] as const)('retires a confirmed %s receipt without forwarding a partial answer', async phase => {
    gap = true
    await forwardToBot({ ...input, autoReturn: true }, vi.fn())
    const [item] = deliveryHistory() as [Delivery]
    gap = false
    const dest = logs.get('Windows')!
    dest[1]!.stream_outcome = phase
    await resumeReturn(item, to)
    expect(deliveryHistory()[0]?.pendingReturn).toBeUndefined()
    expect(deliveryHistory()[0]?.stopped).toBe(phase)
    expect(plans.size).toBe(0)
    await resumeReturn(item, to)
    expect(writes()).toHaveLength(1)
  })

  it('preaddresses a sidebar request and never retargets a draft on disconnect or home replacement', async () => {
    const cloud = endpoint('Cloud')
    const form = (bots: DeviceBot[]) => <CrossDeviceBots initialBot={from} zh={false} bots={bots} onOpen={vi.fn()} />
    const view = render(form([from, to]))
    const send = () => screen.getByRole('button', { name: 'Forward to Bot' }) as HTMLButtonElement
    fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Check this' } })
    await waitFor(() => expect(send().disabled).toBe(false))
    view.rerender(form([from, cloud]))
    expect(send().disabled).toBe(true)
    view.rerender(form([from, { ...to, homeConversationId: 'changed' }]))
    expect(send().disabled).toBe(true)
    view.rerender(form([cloud, to]))
    expect(send().disabled).toBe(true)
    expect(writes()).toHaveLength(0)
    view.rerender(form([cloud, to, from]))
    fireEvent.click(send())
    await waitFor(() => expect(writes().map(([id]) => id)).toEqual(['Windows', 'Mac']))
  })

  it('does not pick between multiple possible recipients', () => {
    render(<CrossDeviceBots initialBot={from} zh={false} bots={[from, to, endpoint('Cloud')]} onOpen={vi.fn()} />)
    fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Check this' } })
    expect((screen.getByRole('button', { name: 'Forward to Bot' }) as HTMLButtonElement).disabled).toBe(true)
    expect(writes()).toHaveLength(0)
  })

  it('continues a live transfer after the panel closes and never replays it on mount', async () => {
    const renderPanel = () => render(<CrossDeviceBots zh={false} bots={[from, to]} onOpen={vi.fn()} />)
    const panel = renderPanel()
    fireEvent.click(screen.getByRole('button', { name: 'Source Bot' }))
    fireEvent.click(await screen.findByRole('option', { name: /Mac/ }))
    fireEvent.click(screen.getByRole('button', { name: 'Destination Bot' }))
    fireEvent.click(await screen.findByRole('option', { name: /Windows/ }))
    fireEvent.change(screen.getByLabelText('Message'), { target: { value: input.note } })
    fireEvent.click(screen.getByRole('button', { name: 'Forward to Bot' }))
    panel.unmount()
    await waitFor(() => expect(writes()).toHaveLength(2))
    renderPanel()
    fireEvent.click(await screen.findByRole('button', { name: 'Check receipt' }))
    await screen.findByText('Reply delivered to the source topic')
    expect(writes().map(([id]) => id)).toEqual(['Windows', 'Mac'])
  })

  it('lets the user quote a real turn, review the result after reopening and send it back', async () => {
    const renderPanel = () => render(<CrossDeviceBots zh={false} bots={[from, to]} onOpen={vi.fn()} />)
    const select = async (name: string, option: RegExp) => {
      fireEvent.click(screen.getByRole('button', { name }))
      fireEvent.click(await screen.findByRole('option', { name: option }))
    }
    const panel = renderPanel()
    await select('Source Bot', /Mac/)
    await select('Destination Bot', /Windows/)
    fireEvent.click(screen.getByRole('button', { name: 'Quote from source' }))
    await screen.findByRole('button', { name: 'Select message' })
    await select('Select message', /Review this change/)
    fireEvent.click(screen.getByLabelText('Automatically return replies'))
    fireEvent.click(screen.getByRole('button', { name: 'Forward to Bot' }))
    await screen.findByText('Reply received')
    expect(writes()).toHaveLength(1)
    panel.unmount()
    renderPanel()
    fireEvent.click(await screen.findByRole('button', { name: 'Check receipt' }))
    await screen.findByText(/Looks good/)
    expect(screen.queryByRole('textbox', { name: 'Message' })).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Forward this reply to the source Bot' }))
    await waitFor(() => expect(screen.getByText('Reply delivered to the source topic')).toBeTruthy())
    fireEvent.click(screen.getByRole('button', { name: 'New transfer' }))
    expect(screen.getByRole('textbox', { name: 'Message' })).toBeTruthy()
    expect(writes()).toHaveLength(2)
  })

  it('handles corrupt localStorage receipts in stillPending and deliveryHistory without throwing and cleans them up', async () => {
    const corruptKey = TRANSFER_PREFIX + 'req-corrupt-1'
    localStorage.setItem(corruptKey, '{not valid json')
    const item: Delivery = {
      request: 'req-corrupt-1',
      response: 'resp-1',
      from,
      to,
      kind: 'question',
      created: Date.now(),
      autoReturn: true,
      pendingReturn: { fingerprint: 'fp-1', zh: false },
    }

    await expect(resumeReturn(item, to)).resolves.toBeUndefined()
    expect(localStorage.getItem(corruptKey)).toBeNull()
    expect(writes()).toHaveLength(0)

    const corruptKey2 = TRANSFER_PREFIX + 'req-corrupt-2'
    localStorage.setItem(corruptKey2, '{"broken":true}')
    expect(deliveryHistory()).toEqual([])
    expect(localStorage.getItem(corruptKey2)).toBeNull()
  })
})
