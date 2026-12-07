import type { BackgroundTaskInfo } from '../api/tauri'
import type { Lang } from '../components/i18n'

export function formatTaskElapsed(secs: number, lang: Lang = 'en'): string {
  if (lang === 'zh') {
    if (secs < 60) return `${secs} 秒`
    const m = Math.floor(secs / 60)
    const s = secs % 60
    return s > 0 ? `${m} 分 ${s} 秒` : `${m} 分`
  }
  if (secs < 60) return `${secs}s`
  const m = Math.floor(secs / 60)
  const s = secs % 60
  return `${m}m${s.toString().padStart(2, '0')}s`
}

/** Running 在前（新的在上），Finished 在后（新结束的在上）。 */
export function partitionTasks(tasks: BackgroundTaskInfo[]): {
  running: BackgroundTaskInfo[]
  finished: BackgroundTaskInfo[]
} {
  const running = tasks.filter((t) => t.status === 'running')
  const finished = tasks.filter((t) => t.status !== 'running')
  running.sort((a, b) => b.startedAtMs - a.startedAtMs)
  finished.sort((a, b) => b.startedAtMs - a.startedAtMs)
  return { running, finished }
}
