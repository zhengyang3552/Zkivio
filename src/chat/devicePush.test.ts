import { readFileSync } from 'node:fs'
import { runInNewContext } from 'node:vm'
import { expect, it, vi } from 'vitest'

const source = readFileSync('public/kivio-push.js', 'utf8')
const address = { environmentId: 'laptop', id: 'abc' }
const origin = 'https://kivio.example'

function harness() {
  const handlers = new Map<string, (event: object) => void>()
  const registration = { scope: origin + '/kivio-push/laptop/', showNotification: vi.fn() }
  const tab = {
    url: origin + '/?env=laptop#chat',
    focused: true, visibilityState: 'visible',
    focus: vi.fn((): Promise<object> => Promise.resolve(tab)), postMessage: vi.fn(),
  }
  const clients = { matchAll: vi.fn(async () => [tab]), openWindow: vi.fn() }
  const self = { registration, clients, addEventListener: handlers.set.bind(handlers) }
  runInNewContext(source, { self, URL })
  function run(type: string, data: object) {
    return new Promise<void>((resolve, reject) => {
      const waitUntil = (promise: Promise<void>) => promise.then(resolve, reject)
      handlers.get(type)!({ waitUntil, data: { json: () => data }, notification: { data, close: vi.fn() } })
    })
  }
  return { registration, tab, clients, run }
}

it('always shows a redacted, replaceable notification and silences a focused app', async () => {
  const { registration, tab, run } = harness()
  const input = { ...address, kind: 'failed', zh: true, text: 'secret' }
  await run('push', input)
  expect(tab.postMessage).toHaveBeenCalledWith({ type: 'kivio-notice-changed', ...address })
  expect(registration.showNotification).toHaveBeenCalledWith('Kivio', {
    body: '运行失败', tag: '["laptop","abc"]', data: address, silent: true, renotify: false, icon: '/icon.png',
  })
  tab.focused = false
  await run('push', input)
  expect(registration.showNotification).toHaveBeenLastCalledWith('Kivio', expect.objectContaining({ silent: false, renotify: false }))
  await run('push', { ...input, environmentId: 'other' })
  await run('push', { ...input, kind: 'unexpected' })
  expect(registration.showNotification).toHaveBeenCalledTimes(2)
})

it('focuses only app clients and opens the cold app with no arbitrary URL or conversation ID', async () => {
  const { tab, clients, run } = harness()
  const payload = { ...address, url: 'https://untrusted.example/', conversationId: 'untrusted' }
  await run('notificationclick', payload)
  expect(tab.postMessage).toHaveBeenCalledWith({ type: 'kivio-notice-open', ...address })
  expect(clients.openWindow).not.toHaveBeenCalled()
  tab.url = origin + '/api/v1/preview/#chat'
  await run('notificationclick', payload)
  expect(tab.focus).toHaveBeenCalledTimes(1)
  expect(clients.openWindow).toHaveBeenCalledWith(origin + '/?env=laptop#chat?kivio-notice=abc')
})
