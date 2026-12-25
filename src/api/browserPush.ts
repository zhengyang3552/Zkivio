// Service worker scopes are disjoint, so an origin can connect independent hosts
// without replacing another host's VAPID key. No session secrets leave the page.
export const pushScript = '/kivio-push.js'
const prefix = '/kivio-push/'
function pushScope(id: string) {
  if (!id || id === '.' || id === '..') throw new Error('Invalid push environment')
  return prefix + encodeURIComponent(id) + '/'
}
// A sign-out or device removal can finish while a platform permission dialog
// or subscription is still outstanding.
let allowed: ReadonlySet<string> | undefined
export const pushPermissionChanged = 'kivio:notification-permission'

export function needsHomeScreen() {
  const apple = /iPhone|iPad|iPod/.test(navigator.userAgent)
    || (navigator.platform === 'MacIntel' && navigator.maxTouchPoints > 1)
  return apple && !(navigator as Navigator & { standalone?: boolean }).standalone
    && !window.matchMedia?.('(display-mode: standalone)').matches
}

export function supportsBrowserPush() {
  return window.isSecureContext !== false && !!navigator.serviceWorker && typeof PushManager !== 'undefined'
}

async function activate(registration: ServiceWorkerRegistration) {
  if (registration.active?.state === 'activated') return
  const worker = registration.installing ?? registration.waiting ?? registration.active
  if (!worker) throw new Error('Notification worker unavailable')
  // serviceWorker.ready waits for control of the page. This worker deliberately
  // doesn't control the application page, only its own push subscription.
  await new Promise<void>((resolve, reject) => {
    const timer = window.setTimeout(() => done(false), 15000)
    function done(ok: boolean) {
      worker!.removeEventListener('statechange', check)
      window.clearTimeout(timer)
      if (ok) resolve()
      else reject(new Error('Notification worker did not activate'))
    }
    function check() {
      if (worker!.state === 'activated' || worker!.state === 'redundant') done(worker!.state === 'activated')
    }
    worker.addEventListener('statechange', check)
    check()
  })
}

export async function subscribeBrowserPush(id: string, publicKey: string) {
  const key = Uint8Array.from(atob(publicKey.replace(/-/g, '+').replace(/_/g, '/')), c => c.charCodeAt(0))
  if (key.length !== 65 || key[0] !== 4) throw new Error('Invalid application server key')
  if (allowed && !allowed.has(id)) throw new Error('Device no longer authorised')
  const registration = await navigator.serviceWorker.register(pushScript, { scope: pushScope(id) })
  await activate(registration)
  const existing = await registration.pushManager.getSubscription()
  if (existing) {
    const current = new Uint8Array(existing.options.applicationServerKey ?? new ArrayBuffer(0))
    if (current.length === key.length && key.every((v, i) => current[i] === v)) return existing
    await existing.unsubscribe()
  }
  const subscription = await registration.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: key })
  if (allowed && !allowed.has(id)) {
    await release(registration)
    throw new Error('Device no longer authorised')
  }
  return subscription
}

async function release(registration: ServiceWorkerRegistration) {
  const subscription = await registration.pushManager.getSubscription().catch(() => null)
  // Revoking browser permission can make either API reject. Still unregister
  // the scope, and let the host forget the endpoint whenever we have it.
  const alerts = await registration.getNotifications?.().catch(() => []) ?? []
  for (const notice of alerts) notice.close()
  await Promise.allSettled([subscription?.unsubscribe(), registration.unregister()])
  return subscription?.endpoint
}

export async function removeBrowserPush(id: string) {
  const scope = pushScope(id)
  const registration = await navigator.serviceWorker?.getRegistration(scope)
  if (registration && new URL(registration.scope).pathname === scope) return release(registration)
}

// The client holds a scoped subscription only while the corresponding credential
// is enabled. Going offline, changing editors and closing the tab are not logout.
export async function pruneBrowserPush(active: ReadonlySet<string>) {
  if (!navigator.serviceWorker) return
  allowed = active
  const scopes = new Set([...active].map(pushScope))
  const all = await navigator.serviceWorker.getRegistrations()
  if (allowed !== active) return
  await Promise.allSettled(all.filter(r => {
    const path = new URL(r.scope).pathname
    return path.startsWith(prefix) && !scopes.has(path)
  }).map(release))
}

export async function closeBrowserNotices(id: string, settled: ReadonlySet<string>) {
  const scope = pushScope(id)
  const registration = await navigator.serviceWorker?.getRegistration(scope)
  if (!registration || new URL(registration.scope).pathname !== scope) return
  const alerts = await registration.getNotifications()
  for (const notice of alerts) {
    if (notice.data?.environmentId === id && settled.has(notice.data.id)) notice.close()
  }
}
