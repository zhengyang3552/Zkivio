// Real host links and queues. Only the model is scripted. The sender restarts
// while the receiver is working, with no browser to forward the answer.
import { createHash, generateKeyPairSync, randomUUID, sign } from 'node:crypto'
import { setTimeout as sleep } from 'node:timers/promises'

export async function probeClient(host, check) {
  const { privateKey, publicKey } = generateKeyPairSync('ec', { namedCurve: 'P-256' })
  const exported = publicKey.export({ format: 'jwk' })
  const jwk = { kty: 'EC', crv: 'P-256', x: exported.x, y: exported.y }
  const dpopProof = (method, url, accessToken) => {
    const target = new URL(url)
    target.search = ''
    target.hash = ''
    const header = Buffer.from(JSON.stringify({ typ: 'dpop+jwt', alg: 'ES256', jwk })).toString('base64url')
    const claims = {
      htm: method.toUpperCase(),
      htu: target.toString(),
      jti: randomUUID(),
      iat: Math.floor(Date.now() / 1000),
      ...(accessToken ? { ath: createHash('sha256').update(accessToken).digest('base64url') } : {}),
    }
    const payload = Buffer.from(JSON.stringify(claims)).toString('base64url')
    const signingInput = `${header}.${payload}`
    const signature = sign('sha256', Buffer.from(signingInput), { key: privateKey, dsaEncoding: 'ieee-p1363' })
    return `${signingInput}.${signature.toString('base64url')}`
  }
  const tokenUrl = host.origin + '/oauth/token'
  const tokenRes = await fetch(tokenUrl, {
    method: 'POST',
    headers: {
      Origin: host.origin,
      'X-Remote-Client': '1',
      'Content-Type': 'application/json',
      DPoP: dpopProof('POST', tokenUrl),
    },
    body: JSON.stringify({
      grant_type: 'urn:ietf:params:oauth:grant-type:token-exchange',
      subject_token: await host.pair(),
      subject_token_type: 'urn:kivio:params:oauth:token-type:environment-bootstrap',
      requested_token_type: 'urn:ietf:params:oauth:token-type:access_token',
      client_label: 'Bot probe',
    }),
    redirect: 'error',
    signal: AbortSignal.timeout(30000),
  })
  check(tokenRes.ok, 'oauth/token returned HTTP ' + tokenRes.status)
  const { access_token: accessToken } = await tokenRes.json()
  check(accessToken, 'missing probe access token')
  const rpcUrl = host.origin + '/api/v1/rpc'
  return async (cmd, args) => {
    const res = await fetch(rpcUrl, {
      method: 'POST',
      headers: {
        Origin: host.origin,
        'X-Remote-Client': '1',
        'Content-Type': 'application/json',
        Authorization: 'DPoP ' + accessToken,
        DPoP: dpopProof('POST', rpcUrl, accessToken),
      },
      body: JSON.stringify({ cmd, args, commandId: randomUUID() }),
      redirect: 'error',
      signal: AbortSignal.timeout(30000),
    })
    check(res.ok, cmd + ' returned HTTP ' + res.status)
    return res.json()
  }
}

export function linkedBotProbe(check, phase) {
  const prompt = 'Delegate probe ' + randomUUID()
  const task = 'Remote job ' + randomUUID()
  const answer = 'Remote result ' + randomUUID()
  const summary = 'Sender resumed ' + randomUUID()
  const operation = randomUUID()
  const release = Promise.withResolvers()
  let calls = 0
  let resumed = 0
  let receipts = []

  async function respond(body, message) {
    const text = JSON.stringify(body.messages.filter(m => m.role === 'user'))
    if (text.includes(answer)) {
      resumed++
      message.content = summary
    } else if (text.includes(task)) {
      calls++
      await release.promise
      message.content = answer
    } else if (text.includes(prompt)) {
      const results = body.messages.filter(m => m.role === 'tool').map(m => m.content)
      const environment = results[0] && JSON.parse(results[0]).linkedEnvironments[0].environment_id
      const destination = results[1] && JSON.parse(results[1]).bots.find(bot => bot.name === 'Receiver')?.id
      const send = { action: 'send', environment_id: environment, to: destination, purpose: 'handoff',
        subject: 'Check fixture', body: task, operation_key: operation }
      // Simulate a missing destination. Reusing the operation key
      // must not turn a missing acknowledgement into an accepted request.
      const missing = { ...send, to: 'missing-bot', operation_key: operation + '-missing' }
      const actions = [{ action: 'list' }, { action: 'list', environment_id: environment }, missing, missing, send, send]
      const i = results.length
      if (i === actions.length) {
        receipts = results
        message.content = 'Waiting for the remote result'
        return
      }
      if (i > actions.length) return
      message.content = ''
      message.tool_calls = [{ index: 0, id: 'call_link_' + i, type: 'function', function: {
        name: 'write', arguments: JSON.stringify({ path: 'tool://bot_send', content: JSON.stringify(actions[i]) }),
      } }]
    }
  }

  async function verify(sender, receiver, restartSender, runtime) {
    phase('persistent one-way link')
    const a = await probeClient(sender, check)
    const b = await probeClient(receiver, check)
    const invite = await b('kivio_peer_settings', { action: 'invite', urls: [receiver.origin] })
    const environment = invite.environmentId
    const { link } = await a('kivio_peer_settings', { action: 'link', url: receiver.origin,
      pairing_code: invite.invitation, expected_environment_id: environment })
    check(link.environmentId === environment && link.access === 'full_access', 'wrong linked host or access')
    const create = (rpc, name) => rpc('bots_create', { input: { name, runtime, includeSchedules: false } })
    const { bot } = await create(a, 'Sender')
    const { conversation } = await a('bots_create_topic_chat', { botId: bot.id, title: 'Handoff' })
    const source = conversation.id
    const target = await create(b, 'Receiver')
    const read = async (rpc, conversationId) => (await rpc('chat_get_conversation', { conversationId })).conversation.messages
    const replies = async () => (await read(b, target.homeConversation.id))
      .filter(m => m.role === 'assistant' && m.content === answer)
    phase('Bot discovery and duplicate-safe handoff')
    try {
      const sent = await a('chat_send_message', {
        conversationId: source, content: prompt, userMessageId: 'msg_' + randomUUID(), attachments: [],
      })
      check(sent.success && receipts.length === 6, 'missing discovery or send results')
      const [links, directory, absent, retry, first, repeated] = receipts.map(value => JSON.parse(value))
      check(links.linkedEnvironments.some(l => l.environment_id === environment)
        && directory.bots.some(bot => bot.id === target.bot.id), 'linked Bot not found')
      check(absent.status === 'unconfirmed' && retry.status === 'unconfirmed' && absent.operation && absent.operation === retry.operation,
        'retry incorrectly reported acceptance without a receipt')
      check(first.status === 'pending' && repeated.status === 'pending' && first.operation && first.operation === repeated.operation,
        'expected a stable receipt for the accepted job')
      for (let i = 0; i < 100 && !calls; i++) await sleep(100)
      check(calls === 1, 'expected exactly one remote job')
      phase('remote completion while sender is offline')
      await restartSender(async () => {
        release.resolve()
        for (let i = 0; i < 100; i++) {
          if ((await replies()).length === 1) return
          await sleep(100)
        }
        check(false, 'no saved remote result while sender was offline')
      })
    } finally {
      release.resolve()
    }
    phase('automatic reply on the original Bot topic')
    for (let i = 0; i < 150; i++) {
      const messages = await read(a, source)
      if (messages.some(m => m.role === 'assistant' && m.content === summary)) {
        check((await replies()).length === 1 && calls === 1,
          'remote reply missing or duplicated')
        check(messages.filter(m => m.role === 'user' && m.content.includes(answer)).length === 1 && resumed === 1,
          'sender did not resume exactly once')
        console.log('PASS linked Bots: discovery, handoff, duplicate suppression, sender restart, automatic reply')
        return
      }
      await sleep(200)
    }
    check(false, 'sender did not receive the remote result')
  }
  return { respond, verify }
}
