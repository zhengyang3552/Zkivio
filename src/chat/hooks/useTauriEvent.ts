import { useEffect, useRef } from 'react'

/**
 * 订阅一个 Tauri 事件，处理「订阅是异步的、但组件可能在 await 期间卸载」这个竞态。
 *
 * 最新回调通过 ref 持有，调用方无需手动维护易错的 deps 数组；保留可选 `deps` 参数
 * 以兼容需要显式重建订阅（例如切换 environment view）的场景。
 *
 * @param subscribe Tauri 侧的 `api.onXxx`，返回 unlisten 的 Promise
 * @param handler   事件处理；卸载后不再被调用，始终读取最新闭包
 * @param deps      可选；变化时重建底层订阅
 */
export function useTauriEvent<T>(
  subscribe: (handler: (payload: T) => void) => Promise<() => void>,
  handler: (payload: T) => void,
  deps: React.DependencyList = [],
): void {
  const handlerRef = useRef(handler)
  handlerRef.current = handler

  useEffect(() => {
    let cancelled = false
    let unlisten: (() => void) | undefined

    void (async () => {
      try {
        const dispose = await subscribe((payload) => {
          if (cancelled) return
          handlerRef.current(payload)
        })
        // await 期间可能已卸载：此时立即退订，否则订阅泄漏。
        if (cancelled) dispose()
        else unlisten = dispose
      } catch (err) {
        console.error('Failed to subscribe Tauri event:', err)
      }
    })()

    return () => {
      cancelled = true
      unlisten?.()
    }
    // subscribe 通常为模块级函数，handler 通过 handlerRef 始终读取最新闭包；
    // 仅在 subscribe 或显式传入的 deps 变化时重建订阅。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [subscribe, ...deps])
}
