import { memo, useEffect, useState } from 'react'
import { Button } from '../components/Button'
import type { Lang } from '../components/i18n'
import { StreamDotLogo } from './StreamDotLogo'

/** 目标会话数据迟迟未到时，多久后才盖上 Logo。须明显长于常见读取耗时（实测 4–40ms）。 */
const DELAYED_LOGO_MS = 400

/**
 * 会话切换的慢加载反馈。列表跨会话复用，读取期间继续显示上一会话；只有读取超过
 * 400ms 才铺底色和 Logo，避免每次切换都「刷新一下」，又不让慢读取看起来像卡死。
 */
export const ConversationLoadingState = memo(function ConversationLoadingState({
  lang = 'zh', retained = false, onRetry,
}: { lang?: Lang; retained?: boolean; onRetry?: () => void }) {
  const [visible, setVisible] = useState(false)
  const [slow, setSlow] = useState(false)
  useEffect(() => {
    const timer = window.setTimeout(() => setVisible(true), DELAYED_LOGO_MS)
    const waiting = !retained ? window.setTimeout(() => setSlow(true), 2000) : undefined
    return () => {
      window.clearTimeout(timer)
      window.clearTimeout(waiting)
    }
  }, [retained])
  if (!visible && !onRetry) return null
  const zh = lang === 'zh'
  const loading = zh ? '正在加载对话' : 'Loading conversation'
  const retry = onRetry && <Button size="sm" onClick={onRetry}>{zh ? '重试' : 'Retry'}</Button>
  if (retained) {
    const syncText = onRetry
      ? (zh ? '同步中断，可继续编辑草稿' : 'Sync interrupted. You can keep editing your draft.')
      : (zh ? '正在同步对话，可先编辑草稿' : 'Syncing conversation. You can edit your draft.')
    return (
      <div role="status" className="chat-content-inset flex min-h-9 min-w-0 shrink-0 items-center justify-center gap-2 px-4 py-1 text-xs text-muted-foreground">
        <span className="min-w-0 truncate whitespace-nowrap" title={syncText}>{syncText}</span>
        {retry && <span className="shrink-0">{retry}</span>}
      </div>
    )
  }
  return (
    <div
      className="chat-content-inset chat-conversation-loading absolute inset-0 z-30 flex flex-col items-center justify-center"
      role="status"
      aria-label={onRetry ? undefined : loading}
    >
      {onRetry ? (
        <div className="flex flex-col items-center gap-3 px-4 text-sm">
          <span>{zh ? '暂时无法从设备加载对话' : 'Could not load this conversation from the device.'}</span>
          {retry}
        </div>
      ) : (
        <div className="relative flex items-center justify-center">
          <StreamDotLogo size={104} />
          {slow ? (
            <span className="chat-conversation-loading__hint absolute left-1/2 top-full mt-2 -translate-x-1/2 whitespace-nowrap text-xs text-muted-foreground">
              {zh ? '正在等待设备响应…' : 'Waiting for the device…'}
            </span>
          ) : (
            <span className="sr-only">{loading}…</span>
          )}
        </div>
      )}
    </div>
  )
})
