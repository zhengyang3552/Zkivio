// Fallback for hosts without change notifications. Never queue another sweep
// while this one is running, or catch up on missed ticks after a suspension.
export function pollVisibleWorkspace(refresh: () => Promise<boolean>) {
  let delay = 10_000
  let timer: ReturnType<typeof setTimeout> | undefined
  let disposed = false
  let running = false
  const schedule = () => {
    if (!disposed && !document.hidden) timer = setTimeout(run, delay)
  }
  async function run() {
    if (disposed || running || document.hidden) return
    running = true
    try {
      delay = await refresh() ? 10_000 : Math.min(delay * 2, 60_000)
    } finally {
      running = false
      schedule()
    }
  }
  function resume() {
    clearTimeout(timer)
    if (!document.hidden) {
      delay = 10_000
      void run()
    }
  }
  schedule()
  document.addEventListener('visibilitychange', resume)
  window.addEventListener('focus', resume)
  window.addEventListener('online', resume)
  return () => {
    disposed = true
    clearTimeout(timer)
    document.removeEventListener('visibilitychange', resume)
    window.removeEventListener('focus', resume)
    window.removeEventListener('online', resume)
  }
}
