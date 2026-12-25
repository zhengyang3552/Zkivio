// node scripts/test-standalone-host.mjs <desktop or standalone kivio binary> [--require-ui] [--browser] [--market-online]
// No model, relay or desktop session required. Keep credentials and child output in memory only.
import { linkedBotProbe, probeClient } from './test-host-bots.mjs'
import { execFileSync, spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { once } from 'node:events'
import { mkdir, mkdtemp, readFile, realpath, rename, rm, writeFile } from 'node:fs/promises'
import { createServer as httpServer } from 'node:http'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'

const flags = process.argv.slice(3)
const browser = flags.includes('--browser')
const marketOnline = flags.includes('--market-online')
const requireUI = browser || flags.includes('--require-ui')
if (!process.argv[2] || flags.some(flag => !['--require-ui', '--browser', '--market-online'].includes(flag)) || !globalThis.WebSocket) {
  console.error('Usage (Node 22+): node scripts/test-standalone-host.mjs <kivio binary> [--require-ui] [--browser] [--market-online]')
  process.exit(2)
}

const binary = resolve(process.argv[2])
const home = await realpath(await mkdtemp(join(tmpdir(), 'kivio-standalone-')))
const data = join(home, 'data')
const blocked = 'http://127.0.0.1:1'
const env = {
  PATH: process.env.PATH, SystemRoot: process.env.SystemRoot,
  HOME: home, CFFIXED_USER_HOME: home, USERPROFILE: home, APPDATA: home, LOCALAPPDATA: home,
  TMPDIR: home, TMP: home, TEMP: home,
  XDG_DATA_HOME: home, XDG_CONFIG_HOME: home, XDG_CACHE_HOME: home,
  // Block background HTTP fetches (e.g. model price updates) outside the test host.
  HTTP_PROXY: blocked, HTTPS_PROXY: blocked, ALL_PROXY: blocked, NO_PROXY: '127.0.0.1,localhost,::1',
}
// Opt-in only. Other background network requests remain blocked.
if (marketOnline) env.NO_PROXY += ',kivio-desktop.xyz,raw.githubusercontent.com'
let phase = 'initial status'
let origin
let host
let cookie
const children = new Set()
const providerId = 'standalone-fixture'
const model = 'fixture-model'
const prompt = 'Reply briefly. Standalone probe ' + randomUUID()
const answer = 'Standalone reply ' + randomUUID()
const taskPrompt = 'Task probe ' + randomUUID()
const taskAnswer = 'Task result ' + randomUUID()
let taskCalls = 0
let completions = 0
const pendingReply = Promise.withResolvers()
const interruptedReply = Promise.withResolvers()
const background = Promise.withResolvers()
const transfer = {
  // Exercise a real workbench envelope larger than ordinary 16 KiB queue mail.
  offline: 'Offline controller ' + randomUUID() + ' ' + '跨机引用'.repeat(1700),
  result: 'Host result ' + randomUUID(),
  resume: 'Host resumed ' + randomUUID(), accepted: 0, resumed: 0, finish: background.resolve,
  request: 'Reload transfer ' + randomUUID(), reply: 'Recovered result ' + randomUUID(),
  started: false, release: pendingReply.resolve,
  interrupt: 'Interrupt transfer ' + randomUUID(), running: false, stop: interruptedReply.resolve,
}
const linkedBots = linkedBotProbe(check, step => { phase = step })

// The only configured provider is this loopback Chat Completions endpoint.
// A fresh response marker proves the persisted assistant turn came from this server.
const provider = httpServer(async (req, res) => {
  try {
    if (req.method !== 'POST' || req.url !== '/v1/chat/completions') return res.writeHead(404).end()
    let raw = ''
    req.setEncoding('utf8')
    for await (const part of req) raw += part
    const body = JSON.parse(raw)
    if (body.model !== model) return res.writeHead(400).end()
    const hasPrompt = body.messages.some(m => m.role === 'user' && JSON.stringify(m.content)?.includes(prompt))
    const hasTask = body.messages.some(m => m.role === 'user' && JSON.stringify(m.content)?.includes(taskPrompt))
    if (hasPrompt) completions++
    if (hasTask) taskCalls++
    const message = { role: 'assistant', content: hasTask ? taskAnswer : hasPrompt ? answer : 'Fixture title' }
    const asking = body.messages.some(m => m.role === 'user' && JSON.stringify(m.content)?.includes('Pending question fixture'))
      && !body.messages.some(m => m.role === 'tool')
    if (asking && body.tools?.some(tool => tool.function?.name === 'ask_user')) {
      message.content = ''
      message.tool_calls = [{ index: 0, id: 'call_ask', type: 'function', function: {
        name: 'ask_user', arguments: JSON.stringify({ questions: [{ id: 'scope', prompt: 'Which scope?',
          options: [{ id: 'full', label: 'Full' }, { id: 'small', label: 'Small' }] }] }),
      } }]
    }
    await linkedBots.respond(body, message)
    if (body.stream) {
      const users = JSON.stringify(body.messages.filter(m => m.role === 'user'))
      if (users.includes(transfer.result)) {
        transfer.resumed++
        message.content = transfer.resume
      } else if (users.includes(transfer.offline)) {
        transfer.accepted++
        await background.promise
        message.content = transfer.result
      }
    }
    // The runtime can append user-role context after the actual prompt. Gate
    // only the original request, never the answer quoted back to its sender.
    const request = body.messages.findLast(m => {
      if (m.role !== 'user') return false
      const text = JSON.stringify(m.content)
      return text?.includes(transfer.request) || text?.includes(transfer.interrupt)
    })
    const content = JSON.stringify(request?.content)
    if (body.stream && content?.includes(transfer.request) && !content.includes(transfer.reply)) {
      transfer.started = true
      await pendingReply.promise
      message.content = transfer.reply
    }
    if (body.stream && content?.includes(transfer.interrupt) && !content.includes('Continue the original task')) {
      transfer.running = true
      await interruptedReply.promise
    }
    const meta = { id: 'chatcmpl-fixture', model, created: Math.floor(Date.now() / 1000) }
    if (body.stream) {
      res.writeHead(200, { 'Content-Type': 'text/event-stream' })
      for (const [delta, finish_reason] of [[message, null], [{}, message.tool_calls ? 'tool_calls' : 'stop']]) {
        const chunk = { ...meta, object: 'chat.completion.chunk', choices: [{ index: 0, delta, finish_reason }] }
        res.write('data: ' + JSON.stringify(chunk) + '\n\n')
      }
      res.end('data: [DONE]\n\n')
    } else {
      res.writeHead(200, { 'Content-Type': 'application/json' })
      res.end(JSON.stringify({ ...meta, object: 'chat.completion', choices: [{ index: 0, message, finish_reason: message.tool_calls ? 'tool_calls' : 'stop' }] }))
    }
  } catch {
    res.destroy()
  }
})

async function configureProvider() {
  provider.listen(0, '127.0.0.1')
  await once(provider, 'listening')
  const baseUrl = 'http://127.0.0.1:' + provider.address().port + '/v1'
  const settings = {
    autoCheckUpdate: false, launchAtStartup: false, onboardingStatus: 'completed',
    providers: [{
      id: providerId, name: 'Loopback fixture', enabled: true, apiFormat: 'openai_chat',
      apiKeys: ['fixture-only'], baseUrl, availableModels: [model], enabledModels: [model],
    }],
    defaultModels: { chat: { providerId, model } }, chatProviderId: providerId, chatModel: model,
    chatMemory: { enabled: false }, chatTools: { enabled: false, skillAutoMatch: false },
    chat: { thinkingEnabled: false, streamEnabled: true },
  }
  const path = join(data, 'settings.json')
  await writeFile(path + '.tmp', JSON.stringify({ settings }), { mode: 0o600, flag: 'wx' })
  await rename(path + '.tmp', path)
}

function verifyTurn(conversation, userMessageId) {
  const { messages } = conversation
  check(messages?.length === 2, 'expected exactly one saved turn')
  check(messages[0].id === userMessageId && messages[0].role === 'user' && messages[0].content === prompt,
    'incorrect saved user message')
  check(messages[1].role === 'assistant' && messages[1].content === answer, 'incorrect saved assistant message')
  check(completions === 1, 'expected exactly one completion for the test prompt')
}

class CheckFailed extends Error {}
function check(ok, detail) {
  if (!ok) throw new CheckFailed(detail)
}

function run(args, daemon = false, root = data) {
  const child = spawn(binary, [...args, '--data-dir', root], {
    cwd: home, env, stdio: ['ignore', daemon ? 'ignore' : 'pipe', 'ignore'],
    timeout: daemon ? 0 : 15000, killSignal: 'SIGKILL',
  })
  children.add(child)
  let stdout = ''
  child.stdout?.setEncoding('utf8').on('data', chunk => { stdout += chunk })
  const done = new Promise(resolve => {
    child.once('error', () => resolve({ code: null }))
    child.once('close', (code, signal) => {
      children.delete(child)
      resolve({ code, signal, stdout })
    })
  })
  return { child, done }
}

async function cli(command, root = data) {
  const { code, stdout } = await run([command, '--json'], false, root).done
  check(code === 0, command + ' exited with code ' + code)
  return JSON.parse(stdout)
}

async function freePort() {
  const server = createServer().listen(0, '127.0.0.1')
  await once(server, 'listening')
  const { port } = server.address()
  server.close()
  await once(server, 'close')
  return String(port)
}

async function startPrimary(environmentId) {
  host = await start(environmentId, data, await freePort())
  origin = host.origin
  return host
}

async function start(environmentId, root, port) {
  const instance = run(['up', '--port', port], true, root)
  const address = 'http://127.0.0.1:' + port
  for (let i = 0; i < 300; i++) {
    check(children.has(instance.child), 'up exited before readiness')
    const raw = await readFile(join(root, 'server-runtime.json'), 'utf8').catch(error => {
      if (error.code !== 'ENOENT') throw error
    })
    if (raw && JSON.parse(raw).pid === instance.child.pid) {
      const status = await cli('status', root)
      check(status.running && status.ownershipLockHeld && status.runtime?.httpBaseUrl === address,
        'unavailable loopback server or ownership lock')
      check(status.runtime.mode === 'headless' && status.descriptor?.environmentId === environmentId,
        'unexpected runtime mode or environment identity')
      const health = await fetch(address + '/api/v1/health', { redirect: 'error', signal: AbortSignal.timeout(8000) })
      check(health.ok && (await health.json()).ok, 'unhealthy host')
      return { ...instance, owner: status.runtime.ownerId, origin: address, pair: async () => (await cli('pair', root)).code }
    }
    await sleep(100)
  }
  throw new CheckFailed('up readiness timeout')
}

async function stop(signal) {
  check(host.child.kill(signal), 'host already stopped')
  const timer = setTimeout(() => host.child.kill('SIGKILL'), 15000)
  const result = await host.done
  clearTimeout(timer)
  if (process.platform !== 'win32') {
    check(signal === 'SIGKILL' ? result.signal === signal : result.code === 0, 'unexpected host exit')
  }
}

async function verifyFrontend() {
  const options = () => ({ redirect: 'error', signal: AbortSignal.timeout(8000) })
  const index = await fetch(origin, options())
  const html = await index.text()
  if (index.status === 503) {
    check(!requireUI, 'packaged host has no embedded frontend')
    check(html.includes('Kivio frontend is unavailable'), 'unexpected frontend failure')
    return 'API-only build'
  }
  check(index.ok && html.includes('name="kivio-remote-web"'), 'missing Remote Web marker')
  const entry = html.match(/<script [^>]*type="module"[^>]*src="([^"]+)"/)?.[1]
  check(entry, 'missing module entry')
  const url = new URL(entry, origin)
  check(url.origin === origin, 'non-local frontend entry')
  const script = await fetch(url, options())
  check(script.ok && script.headers.get('content-type')?.includes('javascript'), 'module was not served')
  const source = new TextDecoder('utf-8', { fatal: true }).decode(await script.arrayBuffer()).trimStart()
  check(source.length > 0 && !source.startsWith('<'), 'invalid module contents')
  return 'embedded frontend'
}

async function request(path, body, expected = 200) {
  const headers = { Origin: origin, 'X-Remote-Client': '1' }
  if (cookie) headers.Cookie = cookie
  if (body) headers['Content-Type'] = 'application/json'
  const response = await fetch(origin + '/api/v1' + path, {
    headers, method: body ? 'POST' : 'GET', body: JSON.stringify(body),
    redirect: 'error', signal: AbortSignal.timeout(body?.cmd === 'market_refresh' ? 120000 : body?.cmd === 'chat_send_message' ? 45000 : 10000),
  })
  check(response.status === expected, (body?.cmd ?? path) + ' returned HTTP ' + response.status)
  return response
}

async function command(cmd, args, commandId, replay = false) {
  const result = await request('/rpc', { cmd, args, commandId })
  check((result.headers.get('x-kivio-command-deduplicated') === '1') === replay,
    cmd + ' returned unexpected receipt status')
  return result.json()
}

async function rpc(cmd, args, commandId, replay = false) {
  const value = await command(cmd, args, commandId, replay)
  check(value.success === true, cmd + ' failed')
  return value.conversation
}

async function verifyMarket(environmentId) {
  const peerRoot = join(home, 'market-peer')
  const peerId = (await cli('status', peerRoot)).environmentId
  check(peerId && peerId !== environmentId, 'market hosts must have different identities')
  const peer = await start(peerId, peerRoot, await freePort())
  try {
    const remote = await probeClient(peer, check)
    const id = 'pandoc'
    const item = snapshot => snapshot.plugins.find(row => row.manifest.id === id)
    const local = snapshot => item(snapshot)?.local
    const snapshot = await command('market_refresh', {}, randomUUID())
    check(snapshot.registry?.sequence > 0 && item(snapshot)?.manifest.channel === 'official', 'missing signed registry')
    check(!local(snapshot) && !local(await remote('market_snapshot', {})), 'unexpected preinstalled package')
    await request('/rpc', { cmd: 'market_install', args: { id } }, 400)
    const install = randomUUID()
    const installed = local(await command('market_install', { id }, install))
    check(installed?.enabled && installed.status === 'ready', 'installation failed')
    const disabled = local(await command('market_set_enabled', { id, enabled: false }, randomUUID()))
    check(disabled?.enabled === false, 'plugin stayed enabled')
    const replay = local(await command('market_install', { id }, install, true))
    check(replay?.packageId === installed.packageId && !replay.enabled, 'retry repeated installation')
    check(!local(await remote('market_snapshot', {})), 'installation crossed environments')
    check(!local(await command('market_uninstall', { id }, randomUUID())), 'plugin still installed')
    console.log('PASS signed registry', snapshot.registry.sequence, snapshot.plugins.length, 'plugins, isolated install, disable, retry and uninstall')
  } finally {
    peer.child.kill('SIGKILL')
    await peer.done
  }
}

async function verifyTask(id, runId, conversationId) {
  for (let i = 0; i < 150; i++) {
    const runs = await command('scheduled_task_runs', { id })
    check(runs.length === 1 && runs[0].id === runId, 'unexpected task execution count')
    const run = runs[0]
    if (!['queued', 'running'].includes(run.status)) {
      check(run.status === 'succeeded' && run.conversationId === conversationId, 'task failed to reach its Bot')
      const { messages } = await rpc('chat_get_conversation', { conversationId })
      check(taskCalls === 1 && messages.some(m => m.id === run.assistantMessageId && m.content === taskAnswer),
        'missing Bot reply or repeated task execution')
      return
    }
    await sleep(100)
  }
  throw new CheckFailed('Bot task timed out')
}

async function receive(socket, type) {
  const { signal } = AbortSignal.timeout(8000)
  while (true) {
    const [event] = await once(socket, 'message', { signal })
    const frame = JSON.parse(event.data)
    if (frame.type === type) return frame
  }
}

async function verifyEvent(environmentId, conversationId) {
  const { ticket } = await (await request('/auth/ws-ticket', {})).json()
  check(ticket, 'missing WebSocket ticket')
  const socket = new WebSocket(origin.replace('http:', 'ws:') + '/ws/v1?ticket=' + encodeURIComponent(ticket))
  try {
    check((await receive(socket, 'hello')).environmentId === environmentId, 'incorrect WebSocket identity')
    const event = 'chat-conversations-changed'
    socket.send(JSON.stringify({ type: 'listen', event }))
    // The pong confirms that this socket processed the preceding subscription.
    socket.send(JSON.stringify({ type: 'ping', ts: 42 }))
    check((await receive(socket, 'pong')).ts === 42, 'incorrect pong')
    const [notification] = await Promise.all([
      receive(socket, 'tauri_event'),
      rpc('chat_delete_conversation', { conversationId }, randomUUID()),
    ])
    check(notification.event === event, 'missing conversation change notification')
  } finally {
    socket.close()
  }
}

async function configureProjects(root, name, remote) {
  const repo = join(home, name)
  const index = join(root, 'conversations')
  await mkdir(index, { recursive: true })
  await mkdir(join(repo, 'app'), { recursive: true })
  const git = (...args) => execFileSync('git', args, { cwd: repo, env, stdio: 'ignore' })
  git('init', '--quiet')
  git('remote', 'add', 'origin', remote)
  // Intentionally use the same project ID on both devices.
  const projects = [{ id: 'proj_shared', name, root_path: join(repo, 'app'), created_at: 1, updated_at: 1 }]
  if (root === data) {
    const sibling = join(home, 'Gamma workspace')
    await mkdir(sibling, { recursive: true })
    projects.push({ id: 'proj_gamma', name: 'Gamma workspace', root_path: sibling, created_at: 2, updated_at: 2 })
  }
  await writeFile(join(index, 'projects.json'), JSON.stringify({ projects }), { mode: 0o600 })
}

function terminateChildren() {
  for (const child of children) child.kill('SIGKILL')
}
process.once('exit', terminateChildren)
try {
  const initial = await cli('status')
  const { environmentId } = initial
  check(environmentId && !initial.running && !initial.ownershipLockHeld && !initial.runtime, 'dirty initial state')
  phase = 'local model configuration'
  await configureProvider()
  if (browser) await configureProjects(data, 'Alpha workspace', 'https://example.invalid/team/fixture.git')
  phase = 'occupied port'
  const rejected = await run(['up', '--port', String(provider.address().port)]).done
  const afterFailure = await cli('status')
  check(rejected.code === 1 && !afterFailure.ownershipLockHeld && !afterFailure.runtime,
    'failed startup retained a lock or published an endpoint')
  phase = 'loopback startup'
  const primary = await startPrimary(environmentId)
  const { owner } = primary
  phase = 'frontend availability'
  const frontend = await verifyFrontend()
  if (browser) {
    phase = 'second host startup'
    const peerRoot = join(home, 'peer')
    const peerId = (await cli('status', peerRoot)).environmentId
    check(peerId && peerId !== environmentId, 'hosts must have distinct identities')
    const peerConfig = JSON.parse(await readFile(join(data, 'settings.json'), 'utf8'))
    peerConfig.settings.chatTools.enabled = true
    await writeFile(join(peerRoot, 'settings.json'), JSON.stringify(peerConfig), { mode: 0o600 })
    await configureProjects(peerRoot, 'Beta workspace', 'git@example.invalid:team/fixture.git')
    const peerPort = await freePort()
    let peer = await start(peerId, peerRoot, peerPort)
    async function restartPeer(whileOffline) {
      const prior = peer
      check(prior.child.kill('SIGKILL'), 'peer stopped unexpectedly')
      await prior.done
      await whileOffline?.()
      peer = await start(peerId, peerRoot, peerPort)
      check(peer.owner !== prior.owner, 'peer owner unchanged after restart')
    }
    try {
      phase = 'browser launch'
      const { verifyHostBrowser } = await import('./test-host-browser.mjs')
      try {
        await verifyHostBrowser(primary, peer, check, step => { phase = step }, restartPeer, transfer)
      } finally {
        transfer.finish()
        transfer.release()
        transfer.stop()
      }
      await linkedBots.verify(peer, primary, restartPeer, { providerId, model })
    } finally {
      peer.child.kill('SIGKILL')
      await peer.done
    }
  }
  phase = 'ownership conflict'
  const rival = await run(['up', '--port', await freePort()]).done
  check(rival.code === 75 && (await cli('status')).runtime?.ownerId === owner, 'second host claimed the data directory')
  phase = 'pairing and authorization'
  await request('/auth/me', undefined, 401)
  const { code } = await cli('pair')
  const login = await request('/auth/login', { credential: code, deviceLabel: 'Standalone smoke' })
  cookie = login.headers.get('set-cookie')?.split(';')[0]
  check(cookie, 'missing session cookie')
  await request('/auth/me', undefined, 204)
  if (marketOnline) {
    phase = 'signed registry and isolated plugin installation'
    await verifyMarket(environmentId)
  }
  phase = 'compressed model database and conditional refresh'
  const catalogResponse = await request('/rpc', { cmd: 'get_model_database', args: {} })
  check(catalogResponse.headers.get('content-encoding') === 'gzip', 'catalog did not negotiate gzip')
  const catalog = await catalogResponse.json()
  check(catalog.snapshotId && catalog.database?._meta, 'missing model snapshot')
  check(await command('get_model_database', { knownSnapshotId: catalog.snapshotId }) === null,
    'unchanged catalog was transferred twice')
  check((await command('get_model_database', { knownSnapshotId: randomUUID() })).snapshotId === catalog.snapshotId,
    'new session did not receive the current catalog')
  phase = 'conversation creation and write receipts'
  const creation = randomUUID()
  const selection = { providerId, model }
  const { id: conversationId } = await rpc('chat_create_conversation', selection, creation)
  check(conversationId, 'missing conversation ID')
  const title = 'Standalone ' + randomUUID()
  await rpc('chat_update_conversation', { conversationId, title }, randomUUID())
  const read = () => rpc('chat_get_conversation', { conversationId })
  check((await read()).title === title, 'title write failed')
  phase = 'local model turn'
  const sendId = randomUUID()
  const userMessageId = 'msg_' + randomUUID()
  const send = { conversationId, content: prompt, userMessageId, attachments: [] }
  await rpc('chat_send_message', send, sendId)
  verifyTurn(await read(), userMessageId)
  phase = 'Bot and scheduled task execution'
  const { homeConversation } = await command('bots_create', {
    input: { name: 'Standalone Bot', runtime: selection, includeSchedules: false },
  }, randomUUID())
  const task = await command('scheduled_task_save', { task: {
    name: 'Standalone task', prompt: taskPrompt, schedule: { kind: 'interval', minutes: 60 },
    target: { kind: 'conversation', conversationId: homeConversation.id }, enabled: false,
  } }, randomUUID())
  const trigger = randomUUID()
  const runTask = replay => command('scheduled_task_run_now', { id: task.id }, trigger, replay)
  const execution = await runTask(false)
  await verifyTask(task.id, execution.id, homeConversation.id)
  phase = 'crash recovery'
  await stop('SIGKILL')
  const crashed = await cli('status')
  check(!crashed.running && !crashed.ownershipLockHeld && !crashed.descriptor,
    'stale descriptor treated as a live host after crash')
  check((await startPrimary(environmentId)).owner !== owner, 'stale host owner')
  await request('/auth/me', undefined, 204)
  check((await rpc('chat_create_conversation', selection, creation, true)).id === conversationId, 'receipt replay changed ID')
  const restored = await read()
  check(restored.title === title, 'conversation not restored')
  verifyTurn(restored, userMessageId)
  phase = 'message receipt replay'
  await rpc('chat_send_message', send, sendId, true)
  verifyTurn(await read(), userMessageId)
  phase = 'Bot task recovery and replay'
  check((await runTask(true)).id === execution.id, 'replayed task changed its run ID')
  await verifyTask(task.id, execution.id, homeConversation.id)
  phase = 'WebSocket handshake and host event'
  await verifyEvent(environmentId, conversationId)
  phase = 'session revocation'
  await request('/auth/logout', {})
  await request('/auth/me', undefined, 401)
  phase = 'shutdown'
  await stop('SIGTERM')
  const final = await cli('status')
  check(!final.running && !final.ownershipLockHeld && (process.platform === 'win32' || !final.runtime),
    'stale lock or runtime after shutdown')
  if (process.platform !== 'win32') {
    phase = 'directory ownership loss'
    await startPrimary(environmentId)
    // Only replace the test directory's lock. The old owner must notice the lost inode and exit.
    await rename(join(data, 'server-owner.sqlite'), join(data, 'retired-owner.sqlite'))
    const timer = setTimeout(() => host.child.kill('SIGKILL'), 20000)
    const result = await host.done
    clearTimeout(timer)
    check(result.code === 1 && !(await cli('status')).running, 'host stayed live after losing ownership')
  }
  console.log('PASS standalone host:', frontend, 'status, bind failure, lock, auth, local model turn, Bot task, crash recovery, receipts, WebSocket events, shutdown')
} catch (error) {
  // Never print child output, HTTP bodies, WebSocket URLs or authentication material.
  const reason = error instanceof CheckFailed ? error.message : error.code ?? error.name
  console.error('FAIL standalone host during ' + phase + ': ' + reason)
  process.exitCode = 1
} finally {
  terminateChildren()
  await host?.done
  provider.close()
  provider.closeAllConnections()
  await rm(home, { recursive: true, force: true, maxRetries: 3 })
}
