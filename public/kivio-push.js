// No fetch handler or cache. Each host has its own scope and VAPID subscription.
const scope = new URL(self.registration.scope)
const labels = {
  completed: ['回复完成', 'Reply ready'],
  failed: ['运行失败', 'Run failed'],
  interrupted: ['运行中断', 'Interrupted'],
  approval: ['等待审批', 'Approval needed'],
  question: ['等待回答', 'Question'],
}
function target(data) {
  if (!data || typeof data.environmentId !== 'string' || typeof data.id !== 'string'
    || !data.id || data.id.length > 256 || !data.environmentId || data.environmentId.length > 256
    || '/kivio-push/' + encodeURIComponent(data.environmentId) + '/' !== scope.pathname) return null
  return { environmentId: data.environmentId, id: data.id }
}

async function windows() {
  const clients = await self.clients.matchAll({ type: 'window', includeUncontrolled: true })
  return clients.filter(client => {
    const url = new URL(client.url)
    return url.origin === scope.origin && ['/', '/index.html'].includes(url.pathname)
      && /^#chat(?:[/?]|$)/.test(url.hash) && !url.searchParams.has('mode')
  })
}

self.addEventListener('push', event => {
  event.waitUntil((async () => {
    let data
    try { data = event.data?.json() } catch { return }
    const address = target(data)
    if (!address || !Object.hasOwn(labels, data.kind)) return
    const clients = await windows()
    for (const client of clients) client.postMessage({ type: 'kivio-notice-changed', ...address })
    // WebKit requires every valid push to display a notification. Replace
    // retries without playing a second sound, even when the app has focus.
    const silent = clients.some(client => client.focused && client.visibilityState === 'visible')
    const tag = JSON.stringify([address.environmentId, address.id])
    await self.registration.showNotification('Kivio', {
      body: labels[data.kind][data.zh === true ? 0 : 1], tag, data: address, silent, renotify: false, icon: '/icon.png',
    })
  })())
})

self.addEventListener('notificationclick', event => {
  event.notification.close()
  event.waitUntil((async () => {
    const address = target(event.notification.data)
    if (!address) return
    const clients = await windows()
    const selected = clients.find(c => new URL(c.url).searchParams.get('env') === address.environmentId)
      ?? clients.find(c => c.focused) ?? clients[0]
    if (selected) {
      try {
        const focused = await selected.focus()
        focused.postMessage({ type: 'kivio-notice-open', ...address })
        return
      } catch { /* The tab may have closed between enumeration and focus. */ }
    }
    const url = new URL('/', scope.origin)
    url.searchParams.set('env', address.environmentId)
    url.hash = 'chat?kivio-notice=' + encodeURIComponent(address.id)
    await self.clients.openWindow(url.href)
  })())
})
