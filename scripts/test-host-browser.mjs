// Exercise the embedded frontend with real host traffic. Never log URLs, codes or response bodies.
import { chromium, expect } from '@playwright/test'
import { probeClient } from './test-host-bots.mjs'

async function signOutFromSettings(page) {
  const expand = page.getByRole('button', { name: /Expand sidebar|展开侧栏/ }).first()
  if (await expand.isVisible()) await expand.click()
  const footer = page.locator('.chat-sidebar-shell .chat-sidebar-footer')
  await expect(footer.locator('.remote-session-dot')).toBeVisible()
  await expect(footer).toHaveCSS('margin-bottom', '0px')
  await footer.getByRole('button', { name: /Settings|设置/ }).click()
  await page.locator('.settings-nav-group').getByText(/^(Remote Access|远程访问)$/).filter({ visible: true }).first().click()
  await page.getByRole('button', { name: /Sign out of Remote Web|退出远程会话/ }).click()
}

export async function verifyHostBrowser(primary, peer, check, phase, restartPeer, transfer) {
  const lanHost = 'kivio-device.local'
  const lan = primary.origin.replace('127.0.0.1', lanHost)
  const origins = new Set([primary.origin, peer.origin, lan])
  const browser = await chromium.launch({
    executablePath: process.env.KIVIO_TEST_CHROME || undefined,
    args: [`--host-resolver-rules=MAP ${lanHost} 127.0.0.1`, '--no-proxy-server'],
  })
  async function visit(name, source, target, insecure = false) {
    phase(name + ' startup')
    const context = await browser.newContext({
      viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, locale: 'en-US',
      serviceWorkers: 'block',
    })
    try {
      await context.route('**/*', route => origins.has(new URL(route.request().url()).origin)
        ? route.continue() : route.abort())
      const page = await context.newPage()
      page.setDefaultTimeout(15000)
      await page.addLocatorHandler(page.getByRole('button', { name: /^(Skip|跳过)$/ }), button => button.click())
      const address = insecure ? lan : target.origin
      let logins = 0
      let grants = 0
      let rpcCount = 0
      let wrongHost = false
      let liveSocket
      page.on('request', request => {
        const url = new URL(request.url())
        if (url.pathname === '/api/v1/auth/login') logins++
        if (url.pathname === '/oauth/token' && request.method() === 'POST') grants++
        if (url.pathname === '/api/v1/rpc' && url.origin !== address) wrongHost = true
      })
      page.on('response', response => {
        const url = new URL(response.url())
        if (url.pathname === '/api/v1/rpc' && url.origin === address
            && response.request().method() === 'POST' && response.ok()) rpcCount++
      })
      page.on('websocket', socket => {
        const url = new URL(socket.url())
        if (url.host === new URL(address).host && url.pathname === '/ws/v1') {
          socket.on('framereceived', () => { liveSocket = socket })
        }
      })
      const code = page.locator('form input[type=password]').first()
      const submit = page.locator('form button[type=submit]').first()
      const connected = page.locator('.chat-sidebar-shell .remote-session-dot[data-status=connected]')
      const error = page.locator('.remote-web-login [role=alert]')
      await page.goto(source, { waitUntil: 'domcontentloaded' })
      await code.waitFor()
      phase(name + ' pairing')
      let pairingCode
      if (insecure) {
        check(!await page.evaluate(() => window.isSecureContext), 'expected insecure LAN origin')
        await code.fill('not-a-one-time-pairing-code')
        await submit.click()
        await error.waitFor()
        check(logins === 0, 'sent a non-pairing credential over LAN HTTP')
        pairingCode = await target.pair()
        await page.goto(lan + '/?host=' + encodeURIComponent(peer.origin) + '#pair=' + encodeURIComponent(pairingCode),
          { waitUntil: 'domcontentloaded' })
        await error.waitFor()
        check(logins === 0 && grants === 0, 'sent a LAN pairing code with a foreign target')
        // Simulate a fresh scan even when both codes point at the same page.
        await page.goto('about:blank')
        await page.goto(lan + '/#pair=' + encodeURIComponent(pairingCode), { waitUntil: 'domcontentloaded' })
      } else {
        await page.locator('input[autocomplete=url]').fill(address)
        await code.fill('invalid-test-code')
        await submit.click()
        await error.waitFor()
        check(grants === 1 && logins === 0, 'failed DPoP request fell back to cookie authentication')
        grants = 0
        await code.fill(await target.pair())
        await submit.click()
      }
      phase(name + ' connection')
      await connected.waitFor({ state: 'attached' })
      await page.locator('.remote-web-login').waitFor({ state: 'detached' })
      await expect.poll(() => Boolean(liveSocket) && rpcCount > 0).toBe(true)
      if (target === peer) {
        phase(name + ' recovery after peer crash')
        const previous = liveSocket
        rpcCount = 0
        await restartPeer()
        await expect.poll(() => previous.isClosed() && liveSocket !== previous && !liveSocket.isClosed() && rpcCount > 0,
          { timeout: 30000 }).toBe(true)
        await connected.waitFor({ state: 'attached' })
      }
      if (insecure) {
        check(!page.url().includes(pairingCode) && !new URL(page.url()).hash.includes('pair='), 'LAN pairing fragment retained')
        check(logins === 1 && grants === 0, 'unexpected LAN pairing exchange')
        phase(name + ' cookie recovery')
        await page.reload({ waitUntil: 'domcontentloaded' })
        await connected.waitFor({ state: 'attached' })
        check(logins === 1, 'LAN reload repeated the login')
        phase(name + ' logout')
        await signOutFromSettings(page)
        await code.waitFor()
      } else {
        phase(name + ' paired device reload')
        rpcCount = 0
        await page.reload({ waitUntil: 'domcontentloaded' })
        await connected.waitFor({ state: 'attached' })
        await expect.poll(() => rpcCount).toBeGreaterThan(0)
        check(logins === 0 && grants === 1, 'repeated pairing or downgraded authentication')
      }
      check(!wrongHost, 'RPC reached the wrong host')
    } finally {
      await context.close()
    }
  }
  try {
    await visit('A to B', primary.origin, peer)
    await visit('B to A', peer.origin, primary)
    await visit('LAN', lan, primary, true)
    await verifyWorkbench(browser, primary, peer, check, phase, restartPeer, transfer)
    console.log('PASS mobile browser: bidirectional pairing, host routing, peer restart, LAN QR, session recovery and logout')
  } finally {
    await browser.close()
  }
}

// Two tabs share a credential store but own independent views. The only
// configured model is the loopback fixture in test-standalone-host.
async function verifyWorkbench(browser, a, b, check, phase, restartPeer, transfer) {
  const context = await browser.newContext({ locale: 'en-US', serviceWorkers: 'block' })
  try {
    context.setDefaultTimeout(15000)
    await context.route('**/*', route => [a.origin, b.origin].includes(new URL(route.request().url()).origin)
      ? route.continue() : route.abort())
    const first = await context.newPage()
    const second = await context.newPage()
    let pageErrors = 0
    for (const tab of [first, second]) tab.on('pageerror', () => { pageErrors++ })
    await first.addLocatorHandler(first.getByRole('button', { name: /^(Skip|跳过)$/ }), button => button.click())
    async function ready(page) {
      await page.locator('.chat-sidebar-shell .remote-session-dot[data-status=connected]').waitFor({ state: 'attached' })
      await page.locator('.remote-web-login').waitFor({ state: 'detached' })
    }
    async function setup(page, host, name) {
      await page.goto(a.origin + '/?host=' + encodeURIComponent(host.origin) + '#pair=' + encodeURIComponent(await host.pair()),
        { waitUntil: 'domcontentloaded' })
      await ready(page)
      return page.evaluate(async botName => {
        const input = { name: botName, runtime: { providerId: 'standalone-fixture', model: 'fixture-model' }, includeSchedules: false }
        return (await window.__TAURI_INTERNALS__.invoke('bots_create', { input })).homeConversation.id
      }, name)
    }
    phase('two tabs with device-scoped conversations')
    const aId = await setup(first, a, 'Device Alpha')
    const bookmark = new URL(first.url())
    bookmark.hash = '#chat/' + encodeURIComponent(aId)
    const destinations = []
    const writes = []
    const signedOut = new Set()
    const inbox = new Set()
    let changes = 0
    first.on('websocket', socket => {
      if (new URL(socket.url()).host !== new URL(b.origin).host) return
      socket.on('framereceived', ({ payload }) => {
        if (typeof payload === 'string' && payload.includes('device-notifications-changed')) changes++
      })
    })
    first.on('response', response => {
      if (!response.ok() || response.request().method() !== 'POST') return
      const u = new URL(response.url())
      if (u.pathname === '/api/v1/auth/logout') signedOut.add(u.origin)
      if (u.pathname === '/api/v1/rpc' && response.request().postDataJSON().cmd === 'device_pending_interactions') {
        inbox.add(u.origin)
      }
    })
    // Browser pairing must not turn either controller into a mail relay.
    const introductions = []
    const admissions = []
    let pairedRequest
    context.on('request', request => {
      const u = new URL(request.url())
      if (u.pathname !== '/api/v1/rpc' || request.method() !== 'POST') return
      const { cmd, args } = request.postDataJSON()
      if (cmd === 'bots_transfer_host' && args.input.action === 'prepare') introductions.push(u.origin)
      if (cmd === 'bots_transfer_host' && args.input.action === 'send') {
        admissions.push(u.origin)
        if (args.input.paired && args.input.body.includes(transfer.request)) pairedRequest = args.input
      }
      if (cmd === 'chat_get_conversation_window' && args.conversationId === aId && request.frame().page() === first) destinations.push(u.origin)
      if (cmd === 'chat_send_message' && args.content !== 'Pending question fixture') writes.push(u.origin)
    })
    await first.goto(bookmark.href)
    const bId = await setup(second, b, 'Device Beta')
    await second.evaluate(conversationId => window.__TAURI_INTERNALS__.invoke('scheduled_task_save', { task: {
      name: 'Beta timer', prompt: 'Local test', schedule: { kind: 'interval', minutes: 60 },
      target: { kind: 'conversation', conversationId }, enabled: false,
    } }), bId)
    const secondUrl = new URL(second.url())
    check(bookmark.searchParams.get('env') && bookmark.searchParams.get('env') !== secondUrl.searchParams.get('env'),
      'pairing did not bind distinct device URLs')
    destinations.length = 0
    await first.reload({ waitUntil: 'domcontentloaded' })
    await ready(first)
    await expect.poll(() => destinations.length).toBeGreaterThan(0)
    check(destinations.every(host => host === a.origin), 'conversation was read on a different host')
    phase('open the two-device directory')
    await first.bringToFront()
    const workbench = first.getByRole('button', { name: /Device workbench|多设备工作台/i })
    phase('start collaboration from a remote Bot without switching projects')
    await first.locator('.kv-bot-sidebar-row').filter({ hasText: 'Device Beta' }).first().click({ button: 'right' })
    await first.getByRole('menuitem', { name: /Collaborate across devices|跨设备协作/ }).click()
    const dialog = first.getByRole('dialog', { name: /Device workbench|多设备工作台/i })
    await expect(dialog.getByRole('button', { name: /Source Bot|来源 Bot/ })).toContainText('Device Beta')
    await expect(dialog.getByRole('button', { name: /Destination Bot|接收 Bot/ })).toContainText('Device Alpha')
    check(first.url() === bookmark.href && !writes.length, 'opening a Bot action changed the active route or sent a message')
    await dialog.getByRole('button', { name: /Directory|目录/ }).click()
    await dialog.getByRole('button', { name: /Device Alpha/ }).first().waitFor()
    await dialog.getByRole('button', { name: /Device Beta/ }).first().waitFor()
    phase('keep projects independent even when both devices have the same Git remote')
    await dialog.getByRole('button', { name: /^Alpha workspace/ }).waitFor()
    await dialog.getByRole('button', { name: /^Beta workspace/ }).waitFor()
    await expect(dialog.getByText(/Repo · 2 devices|同仓 · 2 台/)).toHaveCount(0)
    await dialog.getByRole('button', { name: /^(Tasks|任务)$/ }).click()
    await dialog.getByRole('button', { name: /Beta timer/ }).waitFor()
    await expect.poll(() => inbox.has(a.origin) && inbox.has(b.origin)).toBe(true)
    await first.setViewportSize({ width: 390, height: 844 })
    await expect.poll(() => dialog.evaluate(node =>
      node.getBoundingClientRect().width <= innerWidth && node.scrollWidth <= node.clientWidth + 1,
    )).toBe(true)
    phase('resolve a pending question on its original host')
    const priorChanges = changes
    const turn = second.evaluate(conversationId => window.__TAURI_INTERNALS__.invoke('chat_send_message', {
      conversationId, userMessageId: 'msg_' + crypto.randomUUID(), content: 'Pending question fixture', attachments: [],
    }).then(r => r.success, () => false), bId)
    const readQuestions = () => second.evaluate(() => window.__TAURI_INTERNALS__.invoke('device_pending_interactions'))
    await expect.poll(async () => (await readQuestions()).length, { timeout: 16000 }).toBe(1)
    await expect.poll(() => changes > priorChanges, { timeout: 8000 }).toBe(true)
    const queryFeed = () => second.evaluate(() => window.__TAURI_INTERNALS__.invoke('device_notifications'))
    await expect.poll(async () => (await queryFeed()).items.filter(item =>
      item.kind === 'question' && item.conversationId === bId).length).toBe(1)
    const [question] = await readQuestions()
    check(question.kind === 'input' && question.conversationId === bId, 'incorrect pending question target')
    await dialog.getByRole('button', { name: /Inbox|待处理/ }).click()
    const refresh = dialog.getByRole('button', { name: /Refresh|刷新/ })
    await refresh.click()
    const row = dialog.getByRole('button', { name: /Question|等待回答/ })
    await row.waitFor()
    await second.evaluate(interactionId => window.__TAURI_INTERNALS__.invoke('chat_submit_user_choice', {
      interactionId, answers: { scope: { selectedOptionIds: ['full'] } }, skipped: false,
    }), question.interactionId)
    check(await turn, 'question turn failed')
    await expect.poll(async () => (await queryFeed()).items.filter(n => n.kind === 'question').length).toBe(0)
    await refresh.click()
    await row.waitFor({ state: 'detached' })
    phase('preserve a quoted draft across tab changes and a source restart')
    await dialog.getByRole('button', { name: /Collaborate|协作/ }).click()
    async function choose(label, value) {
      await dialog.getByRole('button', { name: label }).click()
      await dialog.getByRole('option', { name: value }).click()
    }
    const forward = dialog.getByRole('button', { name: /Forward to Bot|转交给接收方/ })
    const delegate = dialog.getByRole('button', { name: /Delegate task|委派任务/ })
    await dialog.getByRole('button', { name: /Quote from source|从来源话题引用/ }).click()
    await choose(/Select message|选择原文/, /Pending question fixture/)
    await delegate.click()
    await dialog.locator('textarea').fill('Keep the original requirements')
    await dialog.getByRole('button', { name: /Directory|目录/ }).click()
    await dialog.getByRole('button', { name: /Collaborate|协作/ }).click()
    await expect(dialog.locator('textarea')).toHaveValue('Keep the original requirements')
    await expect(delegate).toHaveAttribute('aria-pressed', 'true')
    await expect(forward).toBeEnabled()
    await restartPeer(async () => { await expect(forward).toBeDisabled({ timeout: 15000 }) })
    await expect(forward).toBeEnabled({ timeout: 30000 })
    await expect(dialog.getByRole('button', { name: /Source Bot|来源 Bot/ })).toContainText('Device Beta')
    await expect(dialog.getByRole('button', { name: /Destination Bot|接收 Bot/ })).toContainText('Device Alpha')
    await expect(dialog.locator('blockquote')).toContainText('Pending question fixture')
    await expect(dialog.locator('textarea')).toHaveValue('Keep the original requirements')
    phase('delegate from A to B')
    await choose(/Source Bot|来源 Bot/, /Device Alpha/)
    await choose(/Destination Bot|接收 Bot/, /Device Beta/)
    await expect(dialog.locator('blockquote')).toHaveCount(0)
    await dialog.getByText(/Background return for this task only, up to 24 hours|仅本次任务，24 小时内可后台回传/).waitFor()
    await dialog.locator('textarea').fill('Please check this local fixture.')
    await forward.click()
    phase('automatically return the reply from B to A')
    await dialog.getByText(/Reply delivered to the source|来源话题已收到答复/).waitFor({ timeout: 30000 })
    check(writes.length === 0 && introductions.length === 1 && introductions[0] === b.origin
      && admissions.length === 1 && admissions[0] === a.origin, 'task did not use the paired host route')
    phase('close both pages before releasing the destination Bot without any persistent link')
    const origin = await probeClient(a, check)
    const destination = await probeClient(b, check)
    const read = async (rpc, conversationId) => (await rpc('chat_get_conversation', {
      conversationId, markViewed: false,
    })).conversation.messages
    await second.goto('about:blank')
    await dialog.getByRole('button', { name: /New transfer|新建转交/ }).click()
    await dialog.locator('textarea').fill(transfer.request)
    await forward.click()
    await expect.poll(() => transfer.started, { timeout: 15000 }).toBe(true)
    await first.setViewportSize({ width: 1280, height: 800 })
    const beforeClose = first.url()
    await first.goto('about:blank')
    check(pairedRequest, 'missing task-scoped authorization')
    // Reuse the same operation from an independent session with fresh RPC IDs.
    // Even a valid proof must not authorize another body or another address.
    const replay = input => origin('bots_transfer_host', { input })
    await expect(replay({ ...pairedRequest, body: 'changed' })).rejects.toThrow('bots_transfer_host returned HTTP 400')
    await expect(replay({ ...pairedRequest, paired: { ...pairedRequest.paired, baseUrl: a.origin } }))
      .rejects.toThrow('bots_transfer_host returned HTTP 400')
    await Promise.all(Array.from({ length: 4 }, () => replay(pairedRequest)))
    pairedRequest = undefined
    transfer.release()
    const returned = async () => (await read(origin, aId)).filter(m =>
      m.role === 'user' && m.content.includes(transfer.reply) && m.content.includes(transfer.request)).length
    await expect.poll(returned, { timeout: 30000 }).toBe(1)
    check((await read(destination, bId)).filter(m => m.role === 'user' && m.content.includes(transfer.request)).length === 1,
      'paired receiver executed more than once')
    console.log('PASS browser-only pairing: source received the original and result once while both pages were closed')
    await first.goto(beforeClose, { waitUntil: 'domcontentloaded' })
    await ready(first)
    phase('verify automatic recovery before reopening the workbench')
    const count = (page, id, text) => page.evaluate(async ([conversationId, marker]) => {
      const { conversation } = await window.__TAURI_INTERNALS__.invoke('chat_get_conversation', { conversationId })
      return conversation.messages.filter(m => m.role === 'user' && m.content.includes(marker)).length
    }, [id, text])
    await expect.poll(() => count(first, aId, transfer.reply), { timeout: 20000 }).toBe(1)
    await second.goto(secondUrl.href)
    await ready(second)
    check(await count(second, bId, transfer.request) === 1, 'destination task was replayed')
    await first.bringToFront()
    await workbench.click()
    await dialog.getByRole('button', { name: /Collaborate|协作/ }).click()
    const receipt = dialog.locator('.dw-receipt').first()
    await receipt.getByText(/Reply delivered to the source|来源话题已收到答复/).waitFor({ timeout: 30000 })
    check(writes.length === 0 && introductions.length === 2 && admissions.length === 2, 'unexpected Bot recovery writes')
    phase('navigate directly to the destination topic')
    await receipt.getByRole('button', { name: /Destination topic|接收话题/ }).click()
    await expect.poll(() => {
      const current = new URL(first.url())
      return current.searchParams.get('env') === secondUrl.searchParams.get('env') &&
        current.hash === '#chat/' + encodeURIComponent(bId)
    }).toBe(true)
    phase('back and forward across the two devices')
    await first.goBack()
    await expect.poll(() => new URL(first.url()).searchParams.get('env')).toBe(bookmark.searchParams.get('env'))
    await first.goForward()
    await expect.poll(() => new URL(first.url()).searchParams.get('env')).toBe(secondUrl.searchParams.get('env'))
    phase('open the other copy of a project in the owning workspace')
    await first.setViewportSize({ width: 1280, height: 800 })
    await workbench.click()
    await dialog.getByRole('button', { name: /^Alpha workspace/ }).click()
    await first.locator('button[aria-haspopup=menu]').filter({ hasText: 'Alpha workspace' }).first().waitFor()
    check(new URL(first.url()).searchParams.get('env') === bookmark.searchParams.get('env'),
      'project was opened in the wrong environment')
    phase('create a Bot on B from a project on A')
    await first.getByRole('button', { name: /^(New Bot or Group|新建 Bot 或群聊)$/ }).first().click()
    await first.getByRole('menuitem', { name: /^(New Bot|新建 Bot)$/ }).click()
    const modal = first.locator('.kv-bot-create-modal')
    await modal.locator('input[maxlength="64"]').fill('Remote placement')
    const device = modal.getByRole('button', { name: /Runs on|运行设备/ })
    const initialDevice = await device.innerText()
    await device.click()
    const choices = first.getByRole('option')
    await expect(choices).toHaveCount(2)
    const other = (await choices.allInnerTexts()).findIndex(text => text.trim() !== initialDevice.trim())
    check(other >= 0, 'expected a second device')
    await choices.nth(other).click()
    await modal.getByText(/使用该设备的默认智能体|device.s default agent/).waitFor()
    const created = first.waitForResponse(response => {
      const url = new URL(response.url())
      return url.pathname === '/api/v1/rpc' && response.request().method() === 'POST'
        && response.request().postDataJSON().cmd === 'bots_create'
    })
    await modal.locator('button[type=submit]').click()
    const response = await created
    check(response.ok() && new URL(response.url()).origin === b.origin, 'Bot created on wrong host')
    const home = await second.evaluate(async () => {
      const result = await window.__TAURI_INTERNALS__.invoke('bots_get_snapshot')
      return result.bots.find(bot => bot.name === 'Remote placement')?.homeConversationId
    })
    check(home, 'created Bot has no home on B')
    await expect.poll(() => {
      const current = new URL(first.url())
      return current.searchParams.get('env') === secondUrl.searchParams.get('env')
        && current.hash === '#chat/' + encodeURIComponent(home)
    }).toBe(true)
    phase('keep new chat drafts separate across projects and devices')
    const editor = first.locator('.chat-composer-editor:visible').first()
    const project = async name => {
      await workbench.click()
      await dialog.getByRole('button', { name: new RegExp('^' + name) }).click()
      await dialog.waitFor({ state: 'hidden' })
      await first.getByText(name, { exact: true }).last().waitFor()
    }
    await project('Alpha workspace')
    await editor.fill('For Alpha only')
    await project('Gamma workspace')
    await expect(editor).toHaveText('')
    await editor.fill('For Gamma only')
    await project('Beta workspace')
    await expect(editor).toHaveText('')
    await project('Alpha workspace')
    await expect(editor).toHaveText('For Alpha only')
    await project('Gamma workspace')
    await expect(editor).toHaveText('For Gamma only')

    phase('lose both chat response and status response after committing on the original host')
    const priorWrites = writes.length
    let lostStatus = false
    let saved
    const dropResponses = async route => {
      const r = route.request()
      if (r.method() !== 'POST') return route.fallback()
      const { cmd, args, commandId } = r.postDataJSON()
      if (cmd === 'chat_send_message' && !saved) {
        const response = await route.fetch()
        if (response.ok() && (await response.json()).success) saved = { ...args, commandId }
        return route.abort('failed')
      }
      if (cmd === 'kivio_command_status' && saved && args.commandId === saved.commandId) {
        lostStatus = true
        return route.abort('failed')
      }
      if (cmd === 'chat_get_conversation_window' && saved && args.anchorMessageId === saved.userMessageId) {
        return route.abort('failed')
      }
      return route.fallback()
    }
    await first.route('**/api/v1/rpc', dropResponses)
    await editor.press('Enter')
    await expect.poll(() => lostStatus, { timeout: 15000 }).toBe(true)
    const pending = first.getByRole('button', { name: /Check delivery|核对消息/ })
    await pending.waitFor()
    await expect(editor).toHaveText('')
    await first.reload({ waitUntil: 'domcontentloaded' })
    await ready(first)
    await pending.waitFor()
    await first.unroute('**/api/v1/rpc', dropResponses)
    await first.evaluate(() => window.dispatchEvent(new Event('online')))
    await pending.waitFor({ state: 'hidden' })
    await expect(editor).toHaveText('')
    check(writes.length === priorWrites + 1 && writes.at(-1) === a.origin, 'ambiguous chat was resent')
    const committed = await first.evaluate(async ({ conversationId, userMessageId }) => {
      const { conversation } = await window.__TAURI_INTERNALS__.invoke('chat_get_conversation', { conversationId })
      return (conversation.project_id ?? conversation.projectId) === 'proj_gamma'
        && conversation.messages.filter(m => m.role === 'user' && m.id === userMessageId && m.content === 'For Gamma only').length === 1
    }, saved)
    check(committed, 'wrong draft, project or saved message')

    phase('retire an interrupted transfer after a receiver crash')
    await workbench.click()
    await dialog.getByRole('button', { name: /Collaborate|协作/ }).click()
    await choose(/Source Bot|来源 Bot/, /Device Alpha/)
    await choose(/Destination Bot|接收 Bot/, /Device Beta/)
    await dialog.locator('textarea').fill(transfer.interrupt)
    await forward.click()
    await expect.poll(() => transfer.running, { timeout: 15000 }).toBe(true)
    check(writes.length === priorWrites + 1 && admissions.length === 3, 'receiver already returned before crash')
    await restartPeer(async () => transfer.stop())
    const stopped = receipt.getByText(/Transfer failed|协作未完成/)
    await stopped.waitFor({ timeout: 30000 })
    await first.reload({ waitUntil: 'domcontentloaded' })
    await ready(first)
    await workbench.click()
    await dialog.getByRole('button', { name: /Collaborate|协作/ }).click()
    await stopped.waitFor()
    check(writes.length === priorWrites + 1 && admissions.length === 3, 'interrupted transfer was replayed or returned')
    await first.keyboard.press('Escape')
    await dialog.waitFor({ state: 'hidden' })
    console.log('PASS recovery: project drafts, lost response and status, interrupted destination')
    phase('workbench handoff with a lost response and no active controller')
    const invite = await destination('kivio_peer_settings', { action: 'invite', urls: [b.origin] })
    await origin('kivio_peer_settings', { action: 'link', url: b.origin,
      pairing_code: invite.invitation, expected_environment_id: invite.environmentId })
    const create = (rpc, name) => rpc('bots_create', { input: {
      name, runtime: { providerId: 'standalone-fixture', model: 'fixture-model' }, includeSchedules: false,
    } })
    const owner = await create(origin, 'Nightwatch')
    const worker = await create(destination, 'Overnight')
    const topic = owner.homeConversation.id
    const notices = async () => (await origin('device_notifications', {})).items.filter(item => item.conversationId === topic)
    // Bot creation has its own asynchronous onboarding turn. Acknowledge only
    // that event, then replay its stale read receipt after the real return.
    await expect.poll(async () => (await notices()).some(n => n.kind === 'completed'), { timeout: 15000 }).toBe(true)
    const onboarding = (await notices()).map(n => n.id)
    await origin('device_notifications_read', { ids: onboarding })
    const original = first.url()
    await first.reload({ waitUntil: 'domcontentloaded' })
    await ready(first)
    await workbench.click()
    await dialog.getByRole('button', { name: /Collaborate|协作/ }).click()
    await choose(/Source Bot|来源 Bot/, /Nightwatch/)
    await choose(/Destination Bot|接收 Bot/, /Overnight/)
    await dialog.locator('textarea').fill(transfer.offline)
    let admission
    const dropAck = async route => {
      const req = route.request()
      if (req.method() !== 'POST') return route.fallback()
      const { cmd, args } = req.postDataJSON()
      if (cmd !== 'bots_transfer_host' || args.input.action !== 'send') return route.fallback()
      const response = await route.fetch()
      if (response.ok()) admission = args.input
      return route.abort('failed')
    }
    await first.route('**/api/v1/rpc', dropAck)
    await forward.click()
    await expect.poll(() => Boolean(admission) && transfer.accepted, { timeout: 20000 }).toBe(1)
    await first.unroute('**/api/v1/rpc', dropAck)
    await Promise.all([first.goto('about:blank'), second.goto('about:blank')])
    // Repeat from a different authenticated session. Its command receipt scope
    // differs, so the source host must enforce idempotency by request ID.
    await origin('bots_transfer_host', { input: admission })
    transfer.finish()
    await expect.poll(async () => (await read(origin, topic)).filter(m =>
      m.role === 'assistant' && m.content === transfer.resume).length, { timeout: 30000 }).toBe(1)
    const delivered = (await read(origin, topic)).filter(m => m.role === 'user' && m.content.includes(transfer.result))
    check(delivered.length === 1 && delivered[0].content.includes(transfer.offline),
      'missing original task context or duplicated result')
    const journal = await origin('bots_transfer_host', { input: { action: 'list' } })
    check(!JSON.stringify(journal).includes(transfer.offline), 'receipt leaked the original prompt')
    check(journal.items.filter(row => row.requestId === admission.requestId).length === 1,
      'missing or duplicated background receipt')
    check(transfer.accepted === 1 && transfer.resumed === 1 &&
      (await read(destination, worker.homeConversation.id)).filter(m => m.role === 'user' && m.content.includes(transfer.offline)).length === 1,
    'background work was replayed')
    phase('open the notification from an independent client and sync the read receipt')
    await origin('device_notifications_read', { ids: onboarding })
    await expect.poll(async () => (await notices()).filter(n => n.kind === 'completed' && !n.read).length,
      { timeout: 10000 }).toBe(1)
    const noticeId = (await notices()).find(n => n.kind === 'completed' && !n.read).id
    phase('pair a fresh controller')
    const fresh = await browser.newContext({ locale: 'en-US', serviceWorkers: 'block' })
    try {
      await fresh.route('**/*', route => new URL(route.request().url()).origin === a.origin
        ? route.continue() : route.abort())
      const page = await fresh.newPage()
      page.setDefaultTimeout(15000)
      await page.addLocatorHandler(page.getByRole('button', { name: /^(Skip|跳过)$/ }), button => button.click())
      await page.goto(a.origin + '/?host=' + encodeURIComponent(a.origin) + '#pair=' + encodeURIComponent(await a.pair()))
      await ready(page)
      phase('locate the unread badge on the fresh controller')
      await page.getByRole('button', { name: /Unread notifications|未读通知/ }).first().click()
      phase('select the exact background result in the new inbox')
      await page.locator('.dw-entry[data-notification=completed]').filter({ hasText: /Nightwatch/ }).first().click()
      phase('navigate from a notification to the original host topic')
      await expect.poll(() => new URL(page.url()).hash).toBe('#chat/' + encodeURIComponent(topic))
      check(new URL(page.url()).searchParams.get('env') === bookmark.searchParams.get('env'), 'notification routed to wrong device')
      phase('check the read receipt in an independent session')
      await expect.poll(async () => (await notices()).find(n => n.id === noticeId)?.read).toBe(true)
    } finally {
      await fresh.close()
    }
    if (process.env.KIVIO_TEST_WEB_PUSH === '1') {
      const { verifyWebPush } = await import('./test-host-push.mjs')
      await verifyWebPush(a, bookmark.searchParams.get('env'), noticeId, topic, check, phase)
    }
    phase('recover the host-owned receipt on reconnect')
    await Promise.all([first.goto(original), second.goto(secondUrl.href)])
    await Promise.all([ready(first), ready(second)])
    await first.bringToFront()
    await workbench.click()
    await dialog.getByRole('button', { name: /Collaborate|协作/ }).click()
    const recovered = dialog.locator('.dw-receipt').filter({ hasText: 'Nightwatch' })
    await recovered.getByText(/Reply delivered to the source|来源话题已收到答复/).waitFor({ timeout: 30000 })
    check(transfer.accepted === 1 && transfer.resumed === 1, 'reconnecting the controller duplicated a delivery')
    await first.keyboard.press('Escape')
    await dialog.waitFor({ state: 'hidden' })
    console.log('PASS background: lost ACK, both controllers closed, one handoff and reply, fresh inbox navigation and synchronized read')
    phase('multi-tab sign-out with a full storage quota')
    await first.evaluate(() => {
      const write = Storage.prototype.setItem
      Storage.prototype.setItem = function (key, value) {
        if (key.startsWith('kivio:client-store:')) throw new DOMException('Full', 'QuotaExceededError')
        return write.call(this, key, value)
      }
    })
    await signOutFromSettings(first)
    for (const page of [first, second]) {
      await page.locator('input[autocomplete=url]').waitFor()
      check(!new URL(page.url()).searchParams.has('env'), 'logged-out URL retained the device')
    }
    check(pageErrors === 0, 'uncaught page exception during workbench navigation')
    check(signedOut.has(a.origin) && signedOut.has(b.origin), 'missing sign-out confirmation from a host')
    console.log('PASS workbench: isolated tabs, Bot handoff and reply, scoped navigation, shared sign-out')
  } finally {
    await context.close()
  }
}
