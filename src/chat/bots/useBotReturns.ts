import { useEffect, useRef } from 'react'
import type { DeviceDirectory } from '../devices/DeviceWorkbenchData'
import { botKey, deliveryHistory, resumeReturn, RETURN_EVENT, TRANSFER_PREFIX, workbenchBots } from './crossDeviceDelivery'

// The controller may be the only machine with access to both hosts. Reconcile
// independently of the open editor, dialog, or tab. Never replay the initial job.
export function useBotReturns(enabled: boolean, catalog: readonly DeviceDirectory[]) {
  const devices = useRef(catalog)
  devices.current = catalog
  useEffect(() => {
    if (!enabled) return
    let closed = false
    let busy = false
    let timer: number | undefined
    let interval = 1000
    const schedule = (ms: number) => {
      window.clearTimeout(timer)
      if (!closed) timer = window.setTimeout(() => void reconcile(), ms)
    }
    const wake = () => {
      interval = 1000
      schedule(150)
    }
    const reconcile = async () => {
      if (busy || closed) return
      busy = true
      try {
        const items = deliveryHistory().filter(item => item.pendingReturn && item.autoReturn === true)
        if (!items.length) return
        const bots = new Map(workbenchBots(devices.current).filter(bot => !bot.paused).map(bot => [botKey(bot), bot]))
        for (const item of items) {
          if (closed) return
          const target = bots.get(botKey(item.to))
          if (!target || !bots.has(botKey(item.from))) continue
          // A disconnected host or uncertain receipt must not block other transfers.
          await resumeReturn(item, target).catch(() => {})
        }
        schedule(interval)
        interval = Math.min(30000, interval * 2)
      } catch {
        // Storage may be temporarily unavailable in a private browsing context.
        schedule(30000)
      } finally {
        busy = false
      }
    }
    const storage = (event: StorageEvent) => {
      if (event.key?.startsWith(TRANSFER_PREFIX)) wake()
    }
    window.addEventListener('storage', storage)
    window.addEventListener(RETURN_EVENT, wake)
    window.addEventListener('online', wake)
    window.addEventListener('focus', wake)
    wake()
    return () => {
      closed = true
      window.clearTimeout(timer)
      window.removeEventListener('storage', storage)
      window.removeEventListener(RETURN_EVENT, wake)
      window.removeEventListener('online', wake)
      window.removeEventListener('focus', wake)
    }
  }, [enabled])
}
