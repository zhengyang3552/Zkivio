import { lazy, memo, Suspense } from 'react'
import { AppDialogHost } from '../components/AppDialog'
import type { Lang } from '../components/i18n'
import { UpdateCard } from '../settings/public/updates'
import type { BotEndpoint } from './bots/crossDeviceDelivery'
import type { DeviceWorkbenchTarget } from './devices/DeviceWorkbench'
import { PeerThreadViewerDrawer } from './devices/PeerThreadViewerDrawer'
import { ThreadHandoffModal } from './devices/ThreadHandoffModal'
import { ReleaseHighlightsModal } from './releaseHighlights/ReleaseHighlightsModal'
import type { ReleaseHighlightAction, ReleaseHighlightEntry } from './releaseHighlights/catalog'

const DeviceWorkbench = lazy(() => import('./devices/DeviceWorkbench').then((m) => ({
  default: m.DeviceWorkbench,
})))

export interface ChatGlobalOverlaysProps {
  lang: Lang
  popoutNotice: string | null
  updateCardSuppressed: boolean
  activeHighlight: ReleaseHighlightEntry | null
  onCloseHighlight: () => void
  onHighlightAction: (action: ReleaseHighlightAction) => void
  devicesOpen: { initialBot?: BotEndpoint; inbox?: boolean } | null
  onCloseDevices: () => void
  onNavigateDevice: (target: DeviceWorkbenchTarget) => void
  onPeerThreadConnect: (envId: string, threadId: string) => void
  handoffConversationId: string | null
  handoffConversationTitle?: string
  onCloseHandoff: () => void
  onHandoffCompleted: () => void
}

/**
 * 聊天窗口级全局浮层宿主：更新卡、重大更新导览、确认框、多设备工作台、
 * 跨设备会话查看抽屉、会话交接弹窗与独立窗口提示条。
 */
export const ChatGlobalOverlays = memo(function ChatGlobalOverlays({
  lang,
  popoutNotice,
  updateCardSuppressed,
  activeHighlight,
  onCloseHighlight,
  onHighlightAction,
  devicesOpen,
  onCloseDevices,
  onNavigateDevice,
  onPeerThreadConnect,
  handoffConversationId,
  handoffConversationTitle,
  onCloseHandoff,
  onHandoffCompleted,
}: ChatGlobalOverlaysProps) {
  return (
    <>
      {popoutNotice && (
        <div className="pointer-events-none absolute bottom-5 left-1/2 z-50 -translate-x-1/2 rounded-lg bg-neutral-900/90 px-3 py-1.5 text-[12px] text-neutral-50 shadow-lg">
          {popoutNotice}
        </div>
      )}
      <UpdateCard lang={lang} suppressed={updateCardSuppressed} />
      <ReleaseHighlightsModal
        entry={activeHighlight}
        lang={lang}
        onClose={onCloseHighlight}
        onAction={onHighlightAction}
      />
      <AppDialogHost />
      {devicesOpen && (
        <Suspense fallback={null}>
          <DeviceWorkbench
            initialInbox={devicesOpen.inbox}
            initialBot={devicesOpen.initialBot}
            lang={lang}
            onClose={onCloseDevices}
            onNavigate={onNavigateDevice}
          />
        </Suspense>
      )}
      <PeerThreadViewerDrawer
        lang={lang}
        onConnectedToInteract={onPeerThreadConnect}
      />
      <ThreadHandoffModal
        open={Boolean(handoffConversationId)}
        conversationId={handoffConversationId}
        conversationTitle={handoffConversationTitle}
        lang={lang}
        onClose={onCloseHandoff}
        onHandoffCompleted={onHandoffCompleted}
      />
    </>
  )
})
