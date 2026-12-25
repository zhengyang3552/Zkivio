// Opt in with KIVIO_TEST_WEB_PUSH=1. Headless Shell permanently denies
// notification permission. Use an isolated full Chrome profile instead.
// CDP replaces only the vendor's push service, never the service worker.
import { chromium, expect } from '@playwright/test'
import { createECDH, randomBytes, randomUUID } from 'node:crypto'
import { probeClient } from './test-host-bots.mjs'

export async function verifyWebPush(host, environmentId, id, topic, check, phase) {
  const { origin } = host
  phase('register and retire an isolated Web Push subscription')
  const rpc = await probeClient(host, check)
  const { publicKey } = await rpc('device_push_key', {})
  check(Buffer.from(publicKey, 'base64url').length === 65, 'invalid Web Push key')
  const keys = { auth: randomBytes(16).toString('base64url'), p256dh: createECDH('prime256v1').generateKeys().toString('base64url') }
  // The fixture host has alerts disabled. Never dispatch to a real service.
  check(!(await rpc('device_notifications', {})).notificationsEnabled, 'expected alerts off')
  const endpoint = 'https://web.push.apple.com/' + randomUUID()
  const subscription = { endpoint, keys, expirationTime: null }
  await rpc('device_push_subscribe', { subscription, zh: true })
  await rpc('device_push_subscribe', { subscription, zh: true })
  const other = await probeClient(host, check)
  await expect(other('device_push_subscribe', { subscription, zh: true }))
    .rejects.toThrow('device_push_subscribe returned HTTP 400')
  await rpc('device_push_unsubscribe', { endpoint })
  await other('device_push_subscribe', { subscription, zh: true })
  await other('device_push_unsubscribe', { endpoint })
  check((await other('device_push_key', {})).publicKey === publicKey, 'host key changed between sessions')
  const context = await chromium.launchPersistentContext('', {
    headless: true, channel: process.env.KIVIO_TEST_CHROME ? undefined : 'chrome',
    executablePath: process.env.KIVIO_TEST_CHROME || undefined,
    args: ['--disable-background-networking', '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1'],
  })
  try {
    await context.grantPermissions(['notifications'], { origin })
    await context.route('**/*', route => new URL(route.request().url()).origin === origin ? route.continue() : route.abort())
    const page = await context.newPage()
    // Keep the real host's delivery switch off so the fixture can never
    // contact a vendor. Expose the enabled preference to this one test tab.
    await page.route('**/api/v1/rpc', async route => {
      if (route.request().method() !== 'POST' || route.request().postDataJSON().cmd !== 'device_notifications') {
        return route.fallback()
      }
      const response = await route.fetch()
      await route.fulfill({ response, json: { ...await response.json(), notificationsEnabled: true } })
    })
    // Supply a local push-service registration. The app must obtain the
    // correct VAPID key, register the real worker and subscribe on its own.
    await page.addInitScript(({ subscription, publicKey }) => {
      PushManager.prototype.getSubscription = async () => null
      PushManager.prototype.subscribe = async options => {
        const key = btoa(String.fromCharCode(...new Uint8Array(options.applicationServerKey)))
          .replaceAll('+', '-').replaceAll('/', '_').replaceAll('=', '')
        if (key !== publicKey || !options.userVisibleOnly) throw new Error('Wrong subscription settings')
        return { ...subscription, toJSON: () => subscription }
      }
    }, { subscription, publicKey })
    phase('subscribe the real application and close all app pages before push delivery')
    const cdp = await context.newCDPSession(page)
    const scope = '/kivio-push/' + encodeURIComponent(environmentId) + '/'
    let registrationId
    let version
    cdp.on('ServiceWorker.workerRegistrationUpdated', ({ registrations }) => {
      for (const r of registrations) if (r.scopeURL === origin + scope && !r.isDeleted) registrationId = r.registrationId
    })
    cdp.on('ServiceWorker.workerVersionUpdated', ({ versions }) => {
      for (const v of versions) if (v.registrationId === registrationId) version = v
    })
    await cdp.send('ServiceWorker.enable')
    const registered = page.waitForResponse(response => response.request().method() === 'POST'
      && new URL(response.url()).pathname === '/api/v1/rpc'
      && response.request().postDataJSON().cmd === 'device_push_subscribe', { timeout: 15000 })
    await page.goto(origin + '/?host=' + encodeURIComponent(origin) + '#pair=' + encodeURIComponent(await host.pair()))
    check((await registered).ok(), 'host did not accept the browser subscription')
    check(await page.evaluate(() => Notification.permission) === 'granted', 'Chrome denied notification permission')
    await expect.poll(() => version?.status).toBe('activated')
    await page.goto('about:blank')
    await cdp.send('ServiceWorker.stopWorker', { versionId: version.versionId })
    await expect.poll(() => version?.runningStatus).toBe('stopped')
    const send = env => cdp.send('ServiceWorker.deliverPushMessage', {
      origin, registrationId, data: JSON.stringify({ environmentId: env, id, kind: 'completed', zh: true }),
    })
    await send(environmentId)
    await expect.poll(() => version?.runningStatus).toBe('running')
    await send(environmentId)
    await send(randomUUID())
    // Read Chrome's notification registry with a blank same-origin document.
    await page.goto(origin + '/api/v1/health')
    const alerts = () => page.evaluate(async scope => {
      const reg = await navigator.serviceWorker.getRegistration(scope)
      return (await reg.getNotifications()).map(n => ({ title: n.title, body: n.body, data: n.data }))
    }, scope)
    await expect.poll(alerts).toEqual([{ title: 'Kivio', body: '回复完成', data: { environmentId, id } }])
    phase('cold-start from a push deep link and verify its owner')
    await page.goto(origin + '/?env=' + encodeURIComponent(environmentId) + '#chat?kivio-notice=' + encodeURIComponent(id))
    await expect.poll(() => new URL(page.url()).hash, { timeout: 15000 }).toBe('#chat/' + encodeURIComponent(topic))
    check(new URL(page.url()).searchParams.get('env') === environmentId, 'push opened the wrong device')
    await page.evaluate(endpoint => window.__TAURI_INTERNALS__.invoke('device_push_unsubscribe', { endpoint }), endpoint)
    console.log('PASS Web Push: private subscription, stopped worker wake, duplicate and foreign push, redaction, cold navigation (Chrome CDP)')
  } finally {
    await context.close()
  }
}
