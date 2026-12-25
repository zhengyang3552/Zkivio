import {
  pushPermissionChanged, pushScript, subscribeBrowserPush, supportsBrowserPush, removeBrowserPush,
} from '../../api/browserPush'
import { isRemoteWebSession } from '../../api/remoteBridge'
import { subscribeSettings } from '../../api/settingsCache'
import { invokeOnEnvironment } from '../../environment-runtime/public/index'

export type PushAddress = { environmentId: string; id: string }

export function hostPush(environmentId: string) {
  let retired = false
  let subscribed = false
  let desired: 'zh' | 'en' | 'off' | undefined
  let syncing = false
  let retryAt = 0

  async function sync() {
    if (syncing || retired || !desired) return
    syncing = true
    const started = desired
    try {
      if (started === 'off') {
        const endpoint = await removeBrowserPush(environmentId)
        if (endpoint) await invokeOnEnvironment(environmentId, 'device_push_unsubscribe', { endpoint })
      } else {
        const { publicKey } = await invokeOnEnvironment<{ publicKey: string }>(environmentId, 'device_push_key')
        if (retired || desired !== started) return
        const subscription = await subscribeBrowserPush(environmentId, publicKey)
        if (retired || desired !== started) return
        await invokeOnEnvironment(environmentId, 'device_push_subscribe', {
          subscription: subscription.toJSON(), zh: started === 'zh',
        })
        subscribed = desired === started
      }
      // Renew key or endpoint changes on reconnect and during long-lived sessions.
      retryAt = Date.now() + 60 * 60_000
    } catch {
      // Online alerts and the host inbox remain available without Web Push.
      subscribed = false
      retryAt = Date.now() + 60_000
    } finally {
      syncing = false
      if (desired !== started) void sync()
    }
  }

  return {
    active: () => subscribed,
    update(enabled: boolean, zh: boolean) {
      if (!isRemoteWebSession() || !supportsBrowserPush()) return
      const grant = enabled && typeof Notification !== 'undefined' && Notification.permission === 'granted'
      const mode = grant ? zh ? 'zh' : 'en' : 'off'
      if (desired === mode && Date.now() < retryAt) return
      desired = mode
      if (!grant) subscribed = false
      void sync()
    },
    dispose() { retired = true },
  }
}

export function observeBrowserPush(
  refresh: () => void,
  receive: (address: PushAddress, open: boolean) => void,
) {
  if (!isRemoteWebSession() || !navigator.serviceWorker) return
  const store = navigator.serviceWorker
  const message = ({ data, origin, source }: MessageEvent) => {
    if (origin !== location.origin || !source || !('scriptURL' in source)
      || source.scriptURL !== new URL(pushScript, location.origin).href) return
    if (typeof data?.id !== 'string' || typeof data.environmentId !== 'string') return
    if (data.type === 'kivio-notice-open' || data.type === 'kivio-notice-changed') {
      receive({ environmentId: data.environmentId, id: data.id }, data.type === 'kivio-notice-open')
    }
  }
  store.addEventListener('message', message)
  window.addEventListener(pushPermissionChanged, refresh)
  let last: boolean | undefined
  const stopSettings = subscribeSettings(({ chatCompletionNotifications: enabled }) => {
    if (enabled !== last) refresh()
    last = enabled
  })
  const url = new URL(location.href)
  const environmentId = url.searchParams.get('env')
  const id = url.hash.startsWith('#chat?') && new URLSearchParams(url.hash.slice(6)).get('kivio-notice')
  if (environmentId && id) {
    url.hash = 'chat'
    history.replaceState(history.state, '', url)
    receive({ environmentId, id }, true)
  }
  return () => {
    stopSettings()
    store.removeEventListener('message', message)
    window.removeEventListener(pushPermissionChanged, refresh)
  }
}
